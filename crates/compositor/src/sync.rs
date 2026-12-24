//! Explicit sync: apps say when the GPU has finished a buffer, and hear when nobody
//! reads it any more. This is the protocol linux-drm-syncobj-v1.
//!
//! Smithay has it too, but its version 0.7.1 does not always say so: not for a buffer
//! that an app shows twice in a row, nor for one that waits when its surface goes away.

use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    sync::{Arc, Mutex},
};

use anyhow::Context;
use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::{
        calloop::{Interest, Mode, PostAction, RegistrationToken, generic::Generic},
        drm::control::{Device, syncobj},
        rustix::event::{EventfdFlags, eventfd},
        wayland_protocols::wp::linux_drm_syncobj::v1::server::{
            wp_linux_drm_syncobj_manager_v1::{self, WpLinuxDrmSyncobjManagerV1},
            wp_linux_drm_syncobj_surface_v1::{self, WpLinuxDrmSyncobjSurfaceV1},
            wp_linux_drm_syncobj_timeline_v1::{self, WpLinuxDrmSyncobjTimelineV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            Weak as WlWeak, protocol::wl_surface::WlSurface,
        },
    },
    wayland::{
        compositor::{
            Barrier, BufferAssignment, Cacheable, CachedState, CompositorHandler,
            SurfaceAttributes, add_blocker, with_states,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::supports_syncobj_eventfd,
    },
};
use tracing::{debug, warn};

use crate::state::State;

/// Counts up as the GPU finishes its work.
pub struct Timeline {
    device: DrmDeviceFd,
    object: syncobj::Handle,
}

impl Timeline {
    fn import(device: &DrmDeviceFd, file: &OwnedFd) -> io::Result<Self> {
        Ok(Self {
            object: device.fd_to_syncobj(file.as_fd(), false)?,
            device: device.clone(),
        })
    }

    fn reached(&self) -> io::Result<u64> {
        let mut value = [0];
        self.device
            .syncobj_timeline_query(&[self.object], &mut value, false)?;
        Ok(value[0])
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        let _ = self.device.destroy_syncobj(self.object);
    }
}

#[derive(Clone)]
struct SyncPoint {
    timeline: Arc<Timeline>,
    value: u64,
}

impl SyncPoint {
    fn is_reached(&self) -> bool {
        self.timeline
            .reached()
            .is_ok_and(|value| value >= self.value)
    }

    /// Becomes readable when the point is reached, even if the app has not yet asked
    /// the GPU for the work before it.
    fn event(&self) -> io::Result<OwnedFd> {
        let event = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let Timeline { device, object } = &*self.timeline;
        device.syncobj_eventfd(*object, self.value, event.as_fd(), false)?;
        Ok(event)
    }
}

/// An app has shown a buffer. It may use it again when this is dropped, so whatever reads
/// the buffer has to keep this.
pub struct Use(SyncPoint);

impl Drop for Use {
    fn drop(&mut self) {
        let SyncPoint { timeline, value } = &self.0;
        let objects = [timeline.object];
        if let Err(error) = timeline.device.syncobj_timeline_signal(&objects, &[*value]) {
            warn!(%error, "an app does not hear that its buffer is free");
        }
    }
}

/// How a surface uses its buffers. Without explicit sync there is nothing in it.
#[derive(Default)]
pub struct Uses {
    /// The app has given the surface a buffer, or taken it away.
    is_new: bool,
    pub current: Option<Arc<Use>>,
    /// Those before, until somebody takes them.
    pub replaced: Vec<Arc<Use>>,
}

impl Cacheable for Uses {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        if self.is_new {
            let old = std::mem::replace(into, self);
            into.replaced
                .splice(0..0, old.replaced.into_iter().chain(old.current));
        }
    }
}

/// A buffer that the GPU has not finished holds back what the app has committed with it.
pub struct Wait {
    surface: WlSurface,
    barrier: Barrier,
    source: RegistrationToken,
}

/// Belongs to the object that gives a surface explicit sync.
pub struct SyncSurface {
    surface: WlWeak<WlSurface>,
    /// For the next commit.
    acquire: Mutex<Option<SyncPoint>>,
    release: Mutex<Option<SyncPoint>>,
}

/// The one object that a surface can have.
#[derive(Default)]
struct Object(Mutex<Option<WpLinuxDrmSyncobjSurfaceV1>>);

fn object(surface: &WlSurface) -> Option<WpLinuxDrmSyncobjSurfaceV1> {
    with_states(surface, |states| {
        let object = states.data_map.get::<Object>()?;
        object.0.lock().ok()?.clone()
    })
}

impl State {
    pub fn offer_explicit_sync(&mut self, device: DrmDeviceFd) {
        if supports_syncobj_eventfd(&device) {
            self.sync_device = Some(device);
            self.display
                .create_global::<Self, WpLinuxDrmSyncobjManagerV1, ()>(1, ());
        }
    }

    /// Looks at what an app is about to commit. Returns whether the surface has explicit
    /// sync, so that nothing else has to wait for its buffer.
    pub fn sync_explicitly(&mut self, surface: &WlSurface) -> bool {
        let object = object(surface);
        let data = object.as_ref().and_then(Resource::data::<SyncSurface>);
        let take = |point: &Mutex<Option<SyncPoint>>| point.lock().ok()?.take();
        let acquire = data.and_then(|data| take(&data.acquire));
        let release = data.and_then(|data| take(&data.release));
        let result = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let buffer = &attributes.pending().buffer;
            let is_new = buffer.is_some();
            let buffer = match buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => Some(get_dmabuf(buffer).is_ok()),
                _ => None,
            };
            if object.is_some() {
                check(buffer, point(acquire.as_ref()), point(release.as_ref()))?;
            }
            let mut uses = states.cached_state.get::<Uses>();
            *uses.pending() = Uses {
                is_new,
                current: release.map(|point| Arc::new(Use(point))),
                replaced: Vec::new(),
            };
            Ok(())
        });
        let Some(object) = object else { return false };
        match (result, acquire) {
            (Err((error, text)), _) => object.post_error(error, text),
            (Ok(()), Some(acquire)) if !acquire.is_reached() => {
                if let Err(error) = self.wait_for(surface, &acquire) {
                    // Whoever waits for this app's next picture does so in vain, but
                    // nobody sees one that is not finished.
                    warn!(%error, "cannot wait for a buffer of an app");
                    add_blocker(surface, Never);
                }
            }
            _ => {}
        }
        true
    }

    fn wait_for(&mut self, surface: &WlSurface, point: &SyncPoint) -> anyhow::Result<()> {
        let client = surface.client().context("the app is gone")?;
        let barrier = Barrier::new(false);
        let source = Generic::new(point.event()?, Interest::READ, Mode::Level);
        let reached = barrier.clone();
        let source = self.handle.insert_source(source, move |_, _, state| {
            reached.signal();
            state.waits.retain(|wait| wait.barrier != reached);
            state.go_on(&client);
            Ok(PostAction::Remove)
        })?;
        add_blocker(surface, barrier.clone());
        self.waits.push(Wait {
            surface: surface.clone(),
            barrier,
            source,
        });
        Ok(())
    }

    /// Something that an app's commits have waited for is there.
    pub fn go_on(&mut self, client: &Client) {
        let display = self.display.clone();
        self.client_compositor_state(client)
            .blocker_cleared(self, &display);
    }

    /// Gives back the buffers of a surface that is gone, except those that something
    /// still reads.
    pub fn forget_uses(&mut self, surface: &WlSurface) {
        with_states(surface, |states| {
            *states.cached_state.get::<Uses>() = CachedState::default();
        });
        let handle = self.handle.clone();
        let count = self.waits.len();
        self.waits.retain(|wait| {
            let is_gone = wait.surface == *surface;
            if is_gone {
                // It may hold back the surface that this one was a part of.
                wait.barrier.signal();
                handle.remove(wait.source);
            }
            !is_gone
        });
        if self.waits.len() != count
            && let Some(client) = surface.client()
        {
            self.go_on(&client);
        }
    }
}

/// Holds back a commit for good.
struct Never;

impl smithay::wayland::compositor::Blocker for Never {
    fn state(&self) -> smithay::wayland::compositor::BlockerState {
        smithay::wayland::compositor::BlockerState::Cancelled
    }
}

fn point(point: Option<&SyncPoint>) -> Option<(&Arc<Timeline>, u64)> {
    point.map(|point| (&point.timeline, point.value))
}

type Broken = (wp_linux_drm_syncobj_surface_v1::Error, &'static str);

/// `buffer` says whether a new buffer, if there is one, is of the GPU.
fn check<T>(
    buffer: Option<bool>,
    acquire: Option<(&Arc<T>, u64)>,
    release: Option<(&Arc<T>, u64)>,
) -> Result<(), Broken> {
    use wp_linux_drm_syncobj_surface_v1::Error;
    match (buffer, acquire, release) {
        (None, None, None) => Ok(()),
        (None, ..) => Err((Error::NoBuffer, "a point without a buffer")),
        (Some(false), ..) => Err((Error::UnsupportedBuffer, "not a buffer of the GPU")),
        (_, None, _) => Err((Error::NoAcquirePoint, "a buffer without an acquire point")),
        (_, _, None) => Err((Error::NoReleasePoint, "a buffer without a release point")),
        (_, Some((timeline, acquire)), Some((same, release)))
            if Arc::ptr_eq(timeline, same) && release <= acquire =>
        {
            let text = "the release point is not after the acquire point";
            Err((Error::ConflictingPoints, text))
        }
        _ => Ok(()),
    }
}

impl GlobalDispatch<WpLinuxDrmSyncobjManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<WpLinuxDrmSyncobjManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<WpLinuxDrmSyncobjManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &WpLinuxDrmSyncobjManagerV1,
        request: wp_linux_drm_syncobj_manager_v1::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use wp_linux_drm_syncobj_manager_v1::{Error, Request};
        match request {
            Request::GetSurface { id, surface } => {
                debug!("an app syncs a surface explicitly");
                let new = init.init(
                    id,
                    SyncSurface {
                        surface: surface.downgrade(),
                        acquire: Mutex::default(),
                        release: Mutex::default(),
                    },
                );
                if object(&surface).is_some() {
                    let text = "the surface has explicit sync already";
                    return manager.post_error(Error::SurfaceExists, text);
                }
                with_states(&surface, |states| {
                    let object = states.data_map.get_or_insert_threadsafe(Object::default);
                    if let Ok(mut object) = object.0.lock() {
                        *object = Some(new);
                    }
                });
            }
            Request::ImportTimeline { id, fd } => {
                let device = state.sync_device.as_ref();
                match device.map(|device| Timeline::import(device, &fd)) {
                    Some(Ok(timeline)) => {
                        init.init(id, Arc::new(timeline));
                    }
                    Some(Err(error)) => {
                        debug!(%error, "an app shares something that is no timeline");
                        manager.post_error(Error::InvalidTimeline, error.to_string());
                    }
                    None => manager.post_error(Error::InvalidTimeline, "there is no GPU"),
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WpLinuxDrmSyncobjTimelineV1, Arc<Timeline>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpLinuxDrmSyncobjTimelineV1,
        _: wp_linux_drm_syncobj_timeline_v1::Request,
        _: &Arc<Timeline>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // It can only be destroyed. Its points stay.
    }
}

impl Dispatch<WpLinuxDrmSyncobjSurfaceV1, SyncSurface> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &WpLinuxDrmSyncobjSurfaceV1,
        request: wp_linux_drm_syncobj_surface_v1::Request,
        data: &SyncSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use wp_linux_drm_syncobj_surface_v1::{Error, Request};
        let (field, timeline, high, low) = match request {
            Request::SetAcquirePoint {
                timeline,
                point_hi,
                point_lo,
            } => (&data.acquire, timeline, point_hi, point_lo),
            Request::SetReleasePoint {
                timeline,
                point_hi,
                point_lo,
            } => (&data.release, timeline, point_hi, point_lo),
            _ => return,
        };
        if data.surface.upgrade().is_err() {
            return resource.post_error(Error::NoSurface, "the surface is gone");
        }
        if let (Some(timeline), Ok(mut field)) = (timeline.data::<Arc<Timeline>>(), field.lock()) {
            *field = Some(SyncPoint {
                timeline: timeline.clone(),
                value: u64::from(high) << 32 | u64::from(low),
            });
        }
    }

    fn destroyed(
        _: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        _: &WpLinuxDrmSyncobjSurfaceV1,
        data: &SyncSurface,
    ) {
        if let Ok(surface) = data.surface.upgrade() {
            with_states(&surface, |states| {
                if let Some(object) = states.data_map.get::<Object>()
                    && let Ok(mut object) = object.0.lock()
                {
                    *object = None;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use smithay::{reexports::wayland_server::Display, utils::DeviceFd};
    use wp_linux_drm_syncobj_surface_v1::Error;

    use super::*;

    #[test]
    fn a_buffer_needs_both_points_and_points_need_a_buffer() {
        let (one, other) = (Arc::new(1), Arc::new(2));
        let (early, late) = (Some((&one, 1)), Some((&one, 2)));
        let error = |buffer, acquire, release| {
            let result = check(buffer, acquire, release);
            result.map_err(|(error, _)| u32::from(error))
        };
        let is = |error: Error| Err(u32::from(error));
        assert_eq!(error(None, None, None), Ok(()));
        assert_eq!(error(Some(true), early, late), Ok(()));
        assert_eq!(error(Some(true), late, Some((&other, 1))), Ok(()));
        assert_eq!(error(Some(true), late, early), is(Error::ConflictingPoints));
        assert_eq!(
            error(Some(true), early, early),
            is(Error::ConflictingPoints)
        );
        assert_eq!(error(Some(true), None, None), is(Error::NoAcquirePoint));
        assert_eq!(error(Some(true), None, late), is(Error::NoAcquirePoint));
        assert_eq!(error(Some(true), early, None), is(Error::NoReleasePoint));
        assert_eq!(
            error(Some(false), early, late),
            is(Error::UnsupportedBuffer)
        );
        assert_eq!(error(None, early, late), is(Error::NoBuffer));
        assert_eq!(error(None, None, late), is(Error::NoBuffer));
    }

    /// Only with a GPU: `GPU=1 dev/compositor/build.sh test -p roamer-compositor`.
    #[test]
    fn a_buffer_is_free_once_nobody_uses_it() {
        let open = |number| {
            let path = format!("/dev/dri/renderD{number}");
            std::fs::File::options().read(true).write(true).open(path)
        };
        let Some(device) = (128..136).find_map(|number| open(number).ok()) else {
            return eprintln!("no GPU, so this is not tested");
        };
        let device = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(device)));
        let handle = Display::<()>::new().expect("a display").handle();
        let timelines = [(); 3].map(|()| {
            let object = device.create_syncobj(false).expect("a timeline");
            let device = device.clone();
            Arc::new(Timeline { device, object })
        });
        let use_of = |number: usize| Uses {
            is_new: true,
            current: Some(Arc::new(Use(SyncPoint {
                timeline: timelines[number].clone(),
                value: 7,
            }))),
            replaced: Vec::new(),
        };
        let is_free = |number: usize| timelines[number].reached().expect("a value") == 7;

        let mut surface = Uses::default();
        use_of(0).merge_into(&mut surface, &handle);
        let reader = surface.current.clone();
        // A commit without a buffer changes nothing.
        Uses::default().merge_into(&mut surface, &handle);
        assert!(surface.current.is_some());
        // These two have waited, and are applied at once.
        let mut waited = use_of(1);
        use_of(2).merge_into(&mut waited, &handle);
        waited.merge_into(&mut surface, &handle);
        assert_eq!(surface.replaced.len(), 2, "the first and the second");
        surface.replaced.clear();
        assert!(!is_free(0), "somebody still reads it");
        drop(reader);
        assert!(is_free(0) && is_free(1) && !is_free(2));

        // The app takes the picture away.
        let removed = Uses {
            is_new: true,
            ..Uses::default()
        };
        removed.merge_into(&mut surface, &handle);
        surface.replaced.clear();
        assert!(is_free(2) && surface.current.is_none());

        let point = SyncPoint {
            timeline: timelines[0].clone(),
            value: 8,
        };
        let event = point.event().expect("an event");
        let read = |event: &OwnedFd| rustix::io::read(event, &mut [0; 8]).is_ok();
        assert!(!point.is_reached() && !read(&event));
        drop(Use(point.clone()));
        assert!(point.is_reached() && read(&event));
    }
}

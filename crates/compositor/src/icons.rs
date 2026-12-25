//! Finds the icon of each window, and tells the client.
//!
//! What the app itself has given for the window goes first, then the desktop entry of the
//! app, then the icon that X11 apps give, and last that of the app that was started. All
//! files belong to apps that are installed here. A thread of its own reads them, so that
//! nothing else waits.

use std::{
    env, fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use freedesktop_desktop_entry::{DesktopEntry, GenericEntry, desktop_entries};
use image::{ImageFormat, ImageReader, Limits};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{self, Tree},
};
use roamer_protocol::icon::{self, Icon, Picture, SIDES};
use smithay::{
    reexports::{
        calloop::channel::Sender,
        wayland_protocols::xdg::toplevel_icon::v1::server::{
            xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
            xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::GlobalId,
            protocol::{wl_buffer::WlBuffer, wl_shm::Format},
        },
        x11rb::{
            self,
            connection::Connection,
            protocol::{
                Event,
                xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask},
            },
            rust_connection::RustConnection,
        },
    },
    wayland::{
        compositor::with_states,
        shell::xdg::XdgToplevelSurfaceData,
        shm::{BufferData, with_buffer_contents},
    },
};
use tracing::{debug, warn};

use crate::{
    state::State,
    window::{Kind, Window},
};

/// An app can change its icon more often, for example to count messages.
const INTERVAL: Duration = Duration::from_secs(1);
/// No icon that is larger is read, neither from a file nor from an app.
const LARGEST_SIDE: u32 = 1024;
const LARGEST_FILE: u64 = 8 << 20;
/// An app can give more sizes, but nobody needs them.
const MOST_PICTURES: usize = 16;
/// Where to look after the theme of the user. Apps have to be in the first one.
const THEMES: [&str; 3] = ["hicolor", "Adwaita", "breeze"];

/// What is known about the icon of a window.
pub struct WindowIcon {
    /// Something has changed since the last time that somebody looked for it.
    pub is_old: bool,
    /// The client has it.
    pub is_told: bool,
    /// What a Wayland app has set.
    given: Given,
    found: Option<Icon>,
    asked: Option<Instant>,
}

impl Default for WindowIcon {
    fn default() -> Self {
        Self {
            is_old: true,
            is_told: false,
            given: Given::default(),
            found: None,
            asked: None,
        }
    }
}

pub enum ToIcons {
    /// The number of the display for X11 apps. The sender goes once this is connected.
    Display(u32, mpsc::Sender<()>),
    Find(Wanted),
}

pub struct Wanted {
    window: u32,
    given: Given,
    /// The names that the app goes by, the best one first.
    apps: Vec<String>,
    x11: Option<u32>,
}

pub enum FromIcons {
    Found(u32, Icon),
    /// The X11 window has another one now.
    Changed(u32),
}

/// `app` is the icon of the app that is started, as in its desktop entry.
pub fn start(app: Option<String>, to_main: Sender<FromIcons>) -> io::Result<mpsc::Sender<ToIcons>> {
    let (to_icons, messages) = mpsc::channel();
    let run = move || {
        let mut x11 = None;
        for message in messages {
            match message {
                ToIcons::Display(number, _connected) => match X11::connect(number, to_main.clone())
                {
                    Ok(connected) => x11 = Some(connected),
                    Err(error) => warn!(%error, "cannot read the icons of X11 apps"),
                },
                ToIcons::Find(wanted) => {
                    let icon = find(&wanted, x11.as_ref(), app.as_deref());
                    if to_main.send(FromIcons::Found(wanted.window, icon)).is_err() {
                        return;
                    }
                }
            }
        }
    };
    thread::Builder::new().name("icons".to_owned()).spawn(run)?;
    Ok(to_icons)
}

/// Waits for the connection. The agent takes those that are there before the app starts for
/// ours. As long as there are others, somebody still uses the session.
pub fn connect(icons: &mpsc::Sender<ToIcons>, display: u32) {
    let (sender, connected) = mpsc::channel();
    let _ = icons.send(ToIcons::Display(display, sender));
    let _ = connected.recv();
}

fn find(wanted: &Wanted, x11: Option<&X11>, app: Option<&str>) -> Icon {
    let Given { name, pictures } = &wanted.given;
    // This has to run for every X11 window, because it also waits for changes.
    let from_x11 = x11.zip(wanted.x11).map(|(x11, window)| x11.icon(window));
    let given = || (!pictures.is_empty()).then(|| pictures.clone());
    let installed = || {
        let entries = desktop_entries(&[]);
        let entry = wanted.apps.iter().find_map(|app| of_app(&entries, app))?;
        in_themes(entry.icon()?)
    };
    let icon = given()
        .or_else(|| in_themes(name.as_deref()?))
        .or_else(installed)
        .or_else(|| from_x11.filter(|pictures| !pictures.is_empty()))
        .or_else(|| in_themes(app?))
        .unwrap_or_default();
    icon::fit(&icon)
}

/// `Firefox` and `org.mozilla.firefox` are the same app, but not `org.example.firefox`.
fn of_app<'a>(entries: &'a [DesktopEntry], app: &str) -> Option<&'a DesktopEntry> {
    let is_same = |other: &str| other.eq_ignore_ascii_case(app);
    let is_short = |entry: &DesktopEntry| {
        let last = |id: &'_ str| id.rsplit('.').next().unwrap_or_default().to_owned();
        is_same(&last(entry.id())) || entry.id().eq_ignore_ascii_case(&last(app))
    };
    let find = |fits: &dyn Fn(&DesktopEntry) -> bool| {
        let mut entries = entries.iter().filter(|entry| entry.icon().is_some());
        entries.find(|entry| fits(entry))
    };
    find(&|entry| entry.startup_wm_class().is_some_and(is_same))
        .or_else(|| find(&|entry| is_same(entry.id())))
        .or_else(|| find(&is_short))
}

// ---- Files ----

/// The folders with icon themes, and those that only have pictures.
fn folders() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let set = |name| env::var_os(name).filter(|value| !value.is_empty());
    let home = set("HOME").map(PathBuf::from);
    let own = set("XDG_DATA_HOME").map(PathBuf::from);
    let own = own.or_else(|| Some(home.as_ref()?.join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let data: Vec<_> = own.into_iter().chain(env::split_paths(&system)).collect();
    let old = home.map(|home| home.join(".icons"));
    let themes = data.iter().map(|folder| folder.join("icons"));
    let pictures = data.iter().map(|folder| folder.join("pixmaps"));
    (old.into_iter().chain(themes).collect(), pictures.collect())
}

/// The theme that the user has chosen in KDE, or in the settings for GTK apps.
fn chosen_theme() -> Option<String> {
    let set = |name| env::var_os(name).filter(|value| !value.is_empty());
    let settings = set("XDG_CONFIG_HOME").map(PathBuf::from);
    let settings = settings.or_else(|| Some(Path::new(&set("HOME")?).join(".config")))?;
    let read = |file: &str, group: &str, key: &str| {
        let file = GenericEntry::from_path(settings.join(file)).ok()?;
        Some(file.group(group)?.entry(key)?.trim_matches('"').to_owned())
    };
    read("kdeglobals", "Icons", "Theme")
        .or_else(|| read("gtk-4.0/settings.ini", "Settings", "gtk-icon-theme-name"))
        .or_else(|| read("gtk-3.0/settings.ini", "Settings", "gtk-icon-theme-name"))
}

/// Takes a name as in a desktop entry, which can also be the path of a file.
fn in_themes(name: &str) -> Option<Vec<Picture>> {
    let (themes, pictures) = folders();
    in_folders(name, chosen_theme(), &themes, &pictures)
}

fn in_folders(
    name: &str,
    chosen: Option<String>,
    folders: &[PathBuf],
    pictures: &[PathBuf],
) -> Option<Vec<Picture>> {
    if Path::new(name).is_absolute() {
        return load(&[(0, name.into())]);
    }
    // Many entries have it, although they should not.
    let endings = [".png", ".svg", ".xpm"];
    let name = endings
        .iter()
        .find_map(|ending| name.strip_suffix(ending))
        .unwrap_or(name);
    if !is_name(name) {
        return None;
    }
    let mut themes: Vec<_> = chosen.into_iter().collect();
    let mut last = THEMES.map(str::to_owned).to_vec();
    let mut at = 0;
    loop {
        let more = if let Some(theme) = themes.get(at) {
            at += 1;
            let (files, parents) = in_theme(name, theme, folders);
            if let Some(found) = load(&files) {
                return Some(found);
            }
            parents
        } else {
            std::mem::take(&mut last)
        };
        if more.is_empty() && at == themes.len() && last.is_empty() {
            break;
        }
        // Each comes once, so that themes that build on each other make no circle.
        for theme in more {
            if is_name(&theme) && !themes.contains(&theme) {
                themes.push(theme);
            }
        }
    }
    let endings = ["png", "svg"];
    let mut files = folders
        .iter()
        .chain(pictures)
        .flat_map(|folder| endings.map(|ending| (0, folder.join(format!("{name}.{ending}")))));
    files.find_map(|file| load(&[file]))
}

/// It cannot leave the folder that it is looked for in.
fn is_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\0']) && !name.starts_with('.')
}

type Files = Vec<(u32, PathBuf)>;

/// The files with this icon and their sizes, and the themes that this one builds on.
fn in_theme(name: &str, theme: &str, folders: &[PathBuf]) -> (Files, Vec<String>) {
    let index = folders
        .iter()
        .find_map(|folder| GenericEntry::from_path(folder.join(theme).join("index.theme")).ok());
    let Some(index) = index else {
        return Default::default();
    };
    let list = |key| {
        let list = index.group("Icon Theme").and_then(|group| group.entry(key));
        let list = list.unwrap_or_default().split(',').map(str::trim);
        list.filter(|part| !part.is_empty())
    };
    let mut files = Vec::new();
    for part in list("Directories").chain(list("ScaledDirectories")) {
        let number = |key| index.group(part)?.entry(key)?.parse::<u32>().ok();
        let size = number("Size")
            .unwrap_or(0)
            .saturating_mul(number("Scale").unwrap_or(1));
        for folder in folders {
            for ending in ["png", "svg"] {
                let file = folder
                    .join(theme)
                    .join(part)
                    .join(format!("{name}.{ending}"));
                if file.is_file() {
                    files.push((size, file));
                }
            }
        }
    }
    (files, list("Inherits").map(str::to_owned).collect())
}

/// Reads only the files that are needed for [`SIDES`]. A size of 0 is not known.
fn load(files: &[(u32, PathBuf)]) -> Option<Vec<Picture>> {
    let is_drawing = |file: &Path| file.extension().is_some_and(|ending| ending == "svg");
    let (drawings, pictures): (Vec<_>, Vec<_>) =
        files.iter().partition(|(_, file)| is_drawing(file));
    let mut wanted: Vec<_> = pictures.iter().map(|(size, _)| *size).collect();
    let mut missing = Vec::new();
    for side in SIDES {
        let size = |other: &u32| u32::from(side) == *other;
        if !wanted.iter().any(size) {
            missing.push(side);
        }
    }
    let largest = drawings.iter().max_by_key(|(size, _)| *size);
    let drawn = largest.filter(|_| !missing.is_empty());
    let drawn = drawn.and_then(|(_, file)| draw(&read(file)?, &missing));
    wanted.sort_unstable();
    wanted.dedup();
    let is_needed = |size: u32| {
        let exact = SIDES.iter().any(|side| u32::from(*side) == size);
        // Larger ones get smaller, and if there are none, the largest has to do.
        let next = |side: &u16| wanted.iter().find(|other| **other >= u32::from(*side));
        exact
            || drawn.is_none()
                && (missing.iter().any(|side| next(side) == Some(&size))
                    || wanted.last() == Some(&size))
    };
    let mut found: Vec<Picture> = Vec::new();
    for (size, file) in &pictures {
        let is_new = |picture: &Picture| u32::from(picture.side()) != *size;
        if is_needed(*size) && found.iter().all(is_new) {
            found.extend(read(file).and_then(|bytes| decode(&bytes)));
        }
    }
    found.extend(drawn.into_iter().flatten());
    (!found.is_empty()).then_some(found)
}

fn read(file: &Path) -> Option<Vec<u8>> {
    let read = || {
        // Otherwise a pipe could keep us forever.
        if !fs::metadata(file)?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut bytes = Vec::new();
        let length = fs::File::open(file)?
            .take(LARGEST_FILE + 1)
            .read_to_end(&mut bytes)?;
        let is_small = length as u64 <= LARGEST_FILE;
        is_small
            .then_some(bytes)
            .ok_or_else(|| io::ErrorKind::FileTooLarge.into())
    };
    let result: io::Result<_> = read();
    let failed = |error: &io::Error| debug!(%error, file = %file.display(), "cannot read an icon");
    result.inspect_err(failed).ok()
}

fn decode(png: &[u8]) -> Option<Picture> {
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(LARGEST_SIDE);
    limits.max_image_height = Some(LARGEST_SIDE);
    reader.limits(limits);
    let failed = |error: &image::ImageError| debug!(%error, "cannot read an icon");
    let image = reader.decode().inspect_err(failed).ok()?.into_rgba8();
    let size = image.dimensions();
    let mut pixels = image.into_raw();
    swap_red_and_blue(&mut pixels);
    icon::multiply(&mut pixels);
    Picture::new(size, &pixels)
}

fn draw(svg: &[u8], sides: &[u16]) -> Option<Vec<Picture>> {
    let mut options = usvg::Options::default();
    // An icon opens no other files.
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let failed = |error: &usvg::Error| debug!(%error, "cannot read an icon");
    let tree = Tree::from_data(svg, &options).inspect_err(failed).ok()?;
    let size = tree.size();
    let draw = |side: &u16| {
        let length = u32::from(*side);
        let mut pixmap = Pixmap::new(length, length)?;
        let scale = f32::from(*side) / size.width().max(size.height());
        let middle = |length: f32| (f32::from(*side) - length * scale) / 2.0;
        let place = Transform::from_scale(scale, scale)
            .post_translate(middle(size.width()), middle(size.height()));
        resvg::render(&tree, place, &mut pixmap.as_mut());
        let mut pixels = pixmap.take();
        swap_red_and_blue(&mut pixels);
        Picture::new((length, length), &pixels)
    };
    let pictures: Vec<_> = sides.iter().filter_map(draw).collect();
    (!pictures.is_empty()).then_some(pictures)
}

fn swap_red_and_blue(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

// ---- X11 ----

/// A connection of its own, because that of the window manager does not give out icons.
struct X11 {
    connection: Arc<RustConnection>,
    /// `_NET_WM_ICON`
    icon: u32,
}

impl X11 {
    fn connect(number: u32, to_main: Sender<FromIcons>) -> anyhow::Result<Self> {
        let (connection, _) = x11rb::connect(Some(&format!(":{number}")))?;
        let connection = Arc::new(connection);
        let icon = connection
            .intern_atom(false, b"_NET_WM_ICON")?
            .reply()?
            .atom;
        let events = connection.clone();
        let wait = move || {
            while let Ok(event) = events.wait_for_event() {
                if let Event::PropertyNotify(event) = event
                    && event.atom == icon
                    && to_main.send(FromIcons::Changed(event.window)).is_err()
                {
                    return;
                }
            }
        };
        let thread = thread::Builder::new().name("icons of X11".to_owned());
        thread.spawn(wait)?;
        Ok(Self { connection, icon })
    }

    /// Reads the icon, and waits for others from now on.
    fn icon(&self, window: u32) -> Vec<Picture> {
        let read = || {
            let wait = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            self.connection
                .change_window_attributes(window, &wait)?
                .ignore_error();
            let length = u32::try_from(LARGEST_FILE / 4)?;
            let kind = AtomEnum::CARDINAL;
            let asked = self
                .connection
                .get_property(false, window, self.icon, kind, 0, length)?;
            anyhow::Ok(asked.reply()?)
        };
        match read() {
            Ok(reply) => from_x11(&reply.value32().map(Vec::from_iter).unwrap_or_default()),
            Err(error) => {
                // Most likely the window has gone.
                debug!(%error, "cannot read the icon of an X11 app");
                Vec::new()
            }
        }
    }
}

/// Each picture is its width, its height, and its pixels as `0xAARRGGBB`.
fn from_x11(mut numbers: &[u32]) -> Vec<Picture> {
    let mut pictures = Vec::new();
    while let [width, height, rest @ ..] = numbers
        && pictures.len() < MOST_PICTURES
    {
        let length = (*width as usize).checked_mul(*height as usize);
        let Some((pixels, rest)) = length.and_then(|length| rest.split_at_checked(length)) else {
            break;
        };
        if *width.max(height) <= LARGEST_SIDE {
            let mut pixels: Vec<_> = pixels
                .iter()
                .flat_map(|pixel| pixel.to_le_bytes())
                .collect();
            icon::multiply(&mut pixels);
            pictures.extend(Picture::new((*width, *height), &pixels));
        }
        numbers = rest;
    }
    pictures
}

// ---- Wayland ----

/// What a Wayland app has set: a name, and pictures.
#[derive(Clone, Default)]
pub struct Given {
    name: Option<String>,
    pictures: Vec<Picture>,
}

/// Lets Wayland apps set the icon of a window. Smithay 0.7.1 can do that, too, but it ends
/// the connection of an app that destroys an icon and then its buffers, which is right.
pub fn offer(display: &DisplayHandle) -> GlobalId {
    display.create_global::<State, XdgToplevelIconManagerV1, ()>(1, ())
}

impl GlobalDispatch<XdgToplevelIconManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<XdgToplevelIconManagerV1>,
        (): &(),
        data: &mut DataInit<'_, Self>,
    ) {
        let manager = data.init(manager, ());
        for side in SIDES {
            manager.icon_size(side.into());
        }
        manager.done();
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        (): &(),
        _: &DisplayHandle,
        data: &mut DataInit<'_, Self>,
    ) {
        use xdg_toplevel_icon_manager_v1::Request;
        match request {
            Request::CreateIcon { id } => {
                data.init(id, Mutex::default());
            }
            Request::SetIcon { toplevel, icon } => {
                let given = icon.as_ref().and_then(|icon| icon.data::<Mutex<Given>>());
                let given = given.map(|given| lock(given).clone()).unwrap_or_default();
                let toplevel = state.xdg_shell.get_toplevel(&toplevel);
                let id = toplevel.and_then(|toplevel| state.window_of(toplevel.wl_surface()));
                // It counts from the next commit on, but nobody would see the difference.
                if let Some(window) = id.and_then(|id| state.window_mut(id)) {
                    window.icon.given = given;
                    window.icon.is_old = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelIconV1, Mutex<Given>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        given: &Mutex<Given>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use xdg_toplevel_icon_v1::Request;
        let mut given = lock(given);
        match request {
            Request::SetName { icon_name } => given.name = Some(icon_name),
            // The app must not change the picture any more.
            Request::AddBuffer { buffer, .. } if given.pictures.len() < MOST_PICTURES => {
                // Of two with the same size, the last one counts.
                given.pictures.splice(0..0, copy(&buffer));
            }
            _ => {}
        }
    }
}

fn lock(given: &Mutex<Given>) -> MutexGuard<'_, Given> {
    given.lock().unwrap_or_else(PoisonError::into_inner)
}

fn copy(buffer: &WlBuffer) -> Option<Picture> {
    let copy = |start: *const u8, length: usize, data: BufferData| {
        let positive = |value: i32| usize::try_from(value).ok();
        let (offset, stride) = (positive(data.offset)?, positive(data.stride)?);
        let (width, height) = (
            u32::try_from(data.width).ok()?,
            u32::try_from(data.height).ok()?,
        );
        let is_opaque = match data.format {
            Format::Argb8888 => false,
            Format::Xrgb8888 => true,
            _ => return None,
        };
        if width.max(height) > LARGEST_SIDE || offset > length {
            return None;
        }
        // SAFETY: Smithay maps `length` bytes at `start` for as long as this closure runs,
        // and turns a file that the app cuts short into zeros.
        #[expect(unsafe_code)]
        let bytes = unsafe { std::slice::from_raw_parts(start.add(offset), length - offset) };
        let row = width as usize * 4;
        let mut pixels = Vec::with_capacity(row * height as usize);
        for at in 0..height as usize {
            let start = at.checked_mul(stride)?;
            pixels.extend(bytes.get(start..start.checked_add(row)?)?);
        }
        if is_opaque {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel[3] = u8::MAX;
            }
        }
        Picture::new((width, height), &pixels)
    };
    with_buffer_contents(buffer, copy).ok()?
}

// ---- The client ----

impl State {
    /// Looks for the icons that may have changed, and tells the client those that it does
    /// not have. Returns when to look again.
    pub fn show_icons(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        for window in &mut self.windows {
            if window.is_popup() || !window.is_shown() {
                continue;
            }
            let icon = &mut window.icon;
            if icon.is_old {
                let at = icon.asked.map_or(now, |asked| asked + INTERVAL);
                if at <= now {
                    icon.is_old = false;
                    icon.asked = Some(now);
                    let _ = self.icons.send(ToIcons::Find(wanted(window)));
                } else {
                    next = Some(next.map_or(at, |next| next.min(at)));
                }
            }
            // It may have forgotten the window in the meantime.
            window.icon.is_told &= window.is_told();
            if let (Some(link), Some(icon)) = (&self.link, &window.icon.found)
                && window.is_told()
                && !window.icon.is_told
            {
                link.icon(window.id, icon);
                window.icon.is_told = true;
            }
        }
        next
    }

    pub fn icon_message(&mut self, message: FromIcons) {
        match message {
            FromIcons::Found(id, icon) => {
                if let Some(window) = self.window_mut(id)
                    && window.icon.found.as_ref() != Some(&icon)
                {
                    window.icon.found = Some(icon);
                    window.icon.is_told = false;
                }
            }
            FromIcons::Changed(id) => {
                let is_it = |window: &&mut Window| matches!(&window.kind, Kind::X11(it) if it.window_id() == id);
                if let Some(window) = self.windows.iter_mut().find(is_it) {
                    window.icon.is_old = true;
                }
            }
        }
    }
}

fn wanted(window: &Window) -> Wanted {
    let (apps, x11) = match &window.kind {
        Kind::X11(surface) => {
            let apps = vec![surface.class(), surface.instance()];
            (apps, Some(surface.window_id()))
        }
        Kind::Toplevel(toplevel) => {
            let app = with_states(toplevel.wl_surface(), |states| {
                let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
                data.lock().ok()?.app_id.clone()
            });
            (app.into_iter().collect(), None)
        }
        Kind::Popup(_) => Default::default(),
    };
    Wanted {
        window: window.id,
        given: window.icon.given.clone(),
        apps: apps.into_iter().filter(|app| !app.is_empty()).collect(),
        x11,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder for one test, with files in it.
    fn folder(name: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
        let folder = env::temp_dir().join(format!("roamer-icons-{}-{name}", std::process::id()));
        for (file, bytes) in files {
            let file = folder.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }
        folder
    }

    fn png(side: u32, color: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(side, side, image::Rgba(color));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    fn svg(inside: &str) -> Vec<u8> {
        let start = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">"#;
        format!("{start}{inside}</svg>").into_bytes()
    }

    fn first(picture: &Picture) -> [u8; 4] {
        picture.pixels()[..4].try_into().unwrap()
    }

    /// The side and the first pixel of each picture, as blue, green, red and opacity.
    fn shown(found: Option<Vec<Picture>>) -> Vec<(u16, [u8; 4])> {
        let icon = icon::fit(&found.unwrap_or_default());
        icon.iter()
            .map(|picture| (picture.side(), first(picture)))
            .collect()
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    #[test]
    fn a_theme_gives_the_drawn_size_and_then_the_drawing() {
        let index = "[Icon Theme]\nName=T\nInherits=parent,t\nDirectories=16,48,any\n\
            [16]\nSize=16\n[48]\nSize=24\nScale=2\n[any]\nSize=128\nType=Scalable\n";
        let parent = "[Icon Theme]\nName=P\nDirectories=32\nInherits=t\n[32]\nSize=32\n";
        let blue = svg(r##"<rect width="10" height="10" fill="#00f"/>"##);
        let root = folder(
            "theme",
            &[
                ("t/index.theme", index.into()),
                ("t/16/app.png", png(16, RED)),
                ("t/48/app.png", png(48, GREEN)),
                ("t/any/app.svg", blue),
                ("parent/index.theme", parent.into()),
                ("parent/32/other.png", png(32, RED)),
                ("parent/32/broken.png", b"no picture".to_vec()),
                ("lonely.png", png(20, GREEN)),
            ],
        );
        let find = |name: &str| {
            let folders = [root.clone()];
            shown(in_folders(name, Some("t".to_owned()), &folders, &folders))
        };
        let blue = [255, 0, 0, 255];
        let (red, green) = ([0, 0, 255, 255], [0, 255, 0, 255]);
        assert_eq!(
            find("app"),
            [(16, red), (32, blue), (48, green), (96, blue)]
        );
        assert_eq!(find("app.png"), find("app"));
        assert_eq!(find("other"), [(16, red), (32, red)]);
        assert_eq!(find("lonely"), [(16, green), (20, green)]);
        assert_eq!(
            find(root.join("t/16/app.png").to_str().unwrap()),
            [(16, red)]
        );
        for name in [
            "broken",
            "missing",
            "",
            ".",
            "..",
            "../t/16/app",
            "t/16/app",
        ] {
            assert_eq!(find(name), [], "{name}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn large_and_broken_files_are_refused() {
        assert_eq!(decode(&png(LARGEST_SIDE, RED)).unwrap().side(), 1024);
        assert_eq!(decode(&png(LARGEST_SIDE + 1, RED)), None);
        let small = png(16, RED);
        assert_eq!(decode(&small[..small.len() / 2]), None);
        assert_eq!(draw(b"<svg", &SIDES), None);
        assert_eq!(draw(&svg(""), &SIDES), None, "nobody sees it");
        assert!(read(Path::new("/dev/zero")).is_none());
    }

    #[test]
    fn a_drawing_opens_no_other_file() {
        let root = folder("inside", &[("secret.png", png(16, RED))]);
        let path = root.join("secret.png");
        let image = format!(
            r#"<image width="10" height="10" href="{}"/>"#,
            path.display()
        );
        assert_eq!(draw(&svg(&image), &[16]), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn half_clear_colors_are_multiplied() {
        let half = [0, 0, 128, 128];
        assert_eq!(first(&decode(&png(16, [255, 0, 0, 128])).unwrap()), half);
        let red = r##"<rect width="10" height="10" fill="#f00" fill-opacity="0.5"/>"##;
        assert_eq!(first(&draw(&svg(red), &[16]).unwrap()[0]), half);
        assert_eq!(first(&from_x11(&[1, 1, 0x80ff_0000])[0]), half);
    }

    #[test]
    fn icons_of_x11_apps_can_be_broken() {
        let one = [1, 1, 0xff01_0203];
        assert_eq!(from_x11(&one)[0].pixels(), [3, 2, 1, 255]);
        assert_eq!(from_x11(&[]).len(), 0);
        assert_eq!(from_x11(&[2, 2, u32::MAX]).len(), 0);
        assert_eq!(from_x11(&[u32::MAX, u32::MAX, 1]).len(), 0);
        assert_eq!(from_x11(&[&[0, 0], &one[..]].concat()).len(), 1);
        assert_eq!(from_x11(&one.repeat(100)).len(), MOST_PICTURES);
        let mut large = vec![LARGEST_SIDE + 1, 1];
        large.resize(2 + LARGEST_SIDE as usize + 1, u32::MAX);
        assert_eq!(from_x11(&[&large, &one[..]].concat()).len(), 1);
    }

    #[test]
    fn a_window_belongs_to_the_entry_that_names_it_best() {
        let entry = |id: &str, more: &str| {
            let text = format!("[Desktop Entry]\nType=Application\nName=x\nExec=x\n{more}");
            DesktopEntry::from_str(format!("/{id}.desktop"), &text, None::<&[&str]>).unwrap()
        };
        let entries = [
            entry("org.gnome.Example", "Icon=gnome\n"),
            entry("firefox", ""),
            entry("org.mozilla.firefox", "Icon=firefox\n"),
            entry("steam", "Icon=steam\nStartupWMClass=Steam_Main\n"),
            entry("Editor", "Icon=editor\n"),
        ];
        let icon = |app: &str| of_app(&entries, app).and_then(DesktopEntry::icon);
        assert_eq!(icon("org.gnome.example"), Some("gnome"));
        assert_eq!(icon("Firefox"), Some("firefox"));
        assert_eq!(icon("steam_main"), Some("steam"));
        assert_eq!(icon("org.example.editor"), Some("editor"));
        assert_eq!(icon("com.other.Example"), None);
        assert_eq!(icon("unknown"), None);
    }
}

//! What a decoder gives.

/// The decoder cannot go on.
#[derive(Debug, PartialEq, Eq)]
pub struct Broken;

pub trait Decode {
    /// Gives nothing if the decoder waits for more.
    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture<'_>>, Broken>;

    /// For people.
    fn name(&self) -> String;
}

/// Its bytes, and the length of a row.
pub type Plane<'a> = (&'a [u8], usize);

/// 4:2:0
pub struct Picture<'a> {
    pub size: (usize, usize),
    pub brightness: Plane<'a>,
    pub colors: Colors<'a>,
}

pub enum Colors<'a> {
    /// Blue and red.
    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "Windows does not give this")
    )]
    Apart(Plane<'a>, Plane<'a>),
    /// Blue and red take turns.
    Mixed(Plane<'a>),
}

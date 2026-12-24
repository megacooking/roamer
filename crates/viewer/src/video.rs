//! What a decoder gives.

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
    #[cfg_attr(
        not(any(windows, test)),
        expect(dead_code, reason = "FFmpeg does not give this")
    )]
    Mixed(Plane<'a>),
}

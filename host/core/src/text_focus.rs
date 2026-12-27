//! What has the keyboard focus, as each platform finds it out.

/// Nothing known: not a text field.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Focus {
    /// It takes typed text.
    pub editable: bool,
    /// A password field.
    pub secure: bool,
    /// Where the next character will appear: x, y, width, height, 0..1 of the streamed display.
    pub caret: Option<[f32; 4]>,
}

/// `caret` (left, top, right, bottom) as shares of the display `on` (x, y, width, height), if it is
/// there and has a height a line of text can have.
pub fn on_display(caret: (i32, i32, i32, i32), on: (i32, i32, i32, i32)) -> Option<[f32; 4]> {
    let ((l, t, r, b), (x, y, w, h)) = (caret, on);
    let inside = l >= x && l < x + w && t >= y && b <= y + h;
    if w <= 0 || h <= 0 || !inside || b <= t || b - t > h / 3 {
        return None;
    }
    let (w, h) = (w as f32, h as f32);
    let left = (l - x) as f32 / w;
    Some([left, (t - y) as f32 / h, ((r - l).max(0) as f32 / w).min(1.0 - left), (b - t) as f32 / h])
}

#[cfg(test)]
mod tests {
    use super::on_display;

    #[test]
    fn carets() {
        let screen = (-1000, 0, 1000, 500);
        assert_eq!(on_display((-500, 250, -500, 260), screen), Some([0.5, 0.5, 0.0, 0.02]));
        // A field that runs off the side is cut there.
        assert_eq!(on_display((-250, 0, 250, 50), screen), Some([0.75, 0.0, 0.25, 0.1]));
        // On another display, upside down, or as tall as a page.
        assert_eq!(on_display((10, 10, 10, 20), screen), None);
        assert_eq!(on_display((-500, 20, -500, 20), screen), None);
        assert_eq!(on_display((-500, 0, -500, 400), screen), None);
        assert_eq!(on_display((0, 0, 0, 10), (0, 0, 0, 0)), None);
    }
}

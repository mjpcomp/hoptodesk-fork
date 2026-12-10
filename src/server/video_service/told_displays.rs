use std::collections::HashMap;

pub type Rect = (i32, i32, i32, i32);

#[derive(Default)]
pub struct ToldDisplays {
    rects: HashMap<usize, Vec<Rect>>,
}

impl ToldDisplays {
    pub fn told_one(&mut self, display: usize, rect: Rect) {
        let rects = self.rects.entry(display).or_default();
        if !rects.contains(&rect) {
            rects.push(rect);
        }
    }

    pub fn told_everyone(&mut self, display: usize, rect: Rect) {
        self.rects.insert(display, vec![rect]);
    }

    pub fn someone_was_told_otherwise(&self, display: usize, captured: Rect) -> bool {
        self.rects
            .get(&display)
            .map_or(false, |rects| rects.iter().any(|r| *r != captured))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN: Rect = (0, 0, 1024, 768);
    const WOKEN: Rect = (0, 0, 1920, 1080);

    #[test]
    fn a_screen_nobody_was_told_about_needs_no_message() {
        assert!(!ToldDisplays::default().someone_was_told_otherwise(0, WOKEN));
    }

    #[test]
    fn a_capture_of_the_size_given_at_login_needs_no_message() {
        let mut told = ToldDisplays::default();
        told.told_one(0, LOGIN);
        assert!(!told.someone_was_told_otherwise(0, LOGIN));
    }

    #[test]
    fn a_screen_that_grew_after_login_needs_a_message() {
        let mut told = ToldDisplays::default();
        told.told_one(0, LOGIN);
        assert!(told.someone_was_told_otherwise(0, WOKEN));
    }

    #[test]
    fn one_viewer_told_the_old_size_is_enough() {
        let mut told = ToldDisplays::default();
        told.told_one(0, LOGIN);
        told.told_one(0, WOKEN);
        assert!(told.someone_was_told_otherwise(0, WOKEN));
    }

    #[test]
    fn telling_everyone_settles_it() {
        let mut told = ToldDisplays::default();
        told.told_one(0, LOGIN);
        told.told_everyone(0, WOKEN);
        assert!(!told.someone_was_told_otherwise(0, WOKEN));
    }

    #[test]
    fn screens_are_kept_apart() {
        let mut told = ToldDisplays::default();
        told.told_one(1, LOGIN);
        assert!(!told.someone_was_told_otherwise(0, WOKEN));
        assert!(told.someone_was_told_otherwise(1, WOKEN));
    }

    #[test]
    fn a_moved_screen_of_the_same_size_needs_a_message() {
        let mut told = ToldDisplays::default();
        told.told_one(1, (1920, 0, 1920, 1080));
        assert!(told.someone_was_told_otherwise(1, (0, 0, 1920, 1080)));
    }
}

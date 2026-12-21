//! Shared 2D geometry and image output format primitives.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShotFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_preserves_bounds_and_serializes_fields() {
        let rect = Rect { x: -2.0, y: 3.0, width: 8.0, height: 5.0 };
        assert_eq!(rect.x + rect.width, 6.0);
        assert_eq!(rect.y + rect.height, 8.0);
        let json = serde_json::to_value(rect).unwrap();
        assert_eq!(json["width"], 8.0);
        assert_eq!(serde_json::from_value::<Rect>(json).unwrap(), rect);
        assert_ne!(rect, Rect { x: 0.0, ..rect });
    }
}

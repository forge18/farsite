//! Change-triggered timestamped filmstrip contact-sheet composer (re-exported from `farsite-core`).

pub use farsite_core::image_ops::filmstrip::{
    compose_filmstrip, compose_probe_strip, compose_probe_strip_scaled, frames_differ_significantly,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::RenderedFrame;
    use farsite_proto::Rect;

    #[test]
    fn compose_probe_strip_stitches_cropped_targets_and_rejects_empty() {
        let frame = RenderedFrame {
            width: 100,
            height: 80,
            rgba: vec![200u8; 100 * 80 * 4],
        };
        assert!(compose_probe_strip(&frame, &[], 8).is_err());
        let strip = compose_probe_strip(
            &frame,
            &[
                (
                    "@g1:e2".into(),
                    Rect {
                        x: 5.0,
                        y: 5.0,
                        width: 30.0,
                        height: 20.0,
                    },
                ),
                (
                    "@g1:e5".into(),
                    Rect {
                        x: 50.0,
                        y: 10.0,
                        width: 40.0,
                        height: 25.0,
                    },
                ),
            ],
            4,
        )
        .unwrap();
        assert!(strip.width >= 200 && strip.height >= 40);
        assert_eq!(strip.rgba.len(), (strip.width * strip.height * 4) as usize);
    }
}

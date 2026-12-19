//! Mid-session attachable/detachable chromeless native viewport host.
//!
//! Strictly a bare page canvas (no URL bar, back/forward buttons, tab strip, or browser chrome).

use crate::offscreen::{PaintBackend, PaintError, RenderedFrame, render_rgba};
use farsite_dom::SimDocument;
use winit::dpi::LogicalSize;
use winit::window::WindowAttributes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromelessWindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub decorations: bool,
}

impl Default for ChromelessWindowConfig {
    fn default() -> Self {
        Self {
            title: "farsite viewport".into(),
            width: 1280,
            height: 720,
            decorations: true,
        }
    }
}

impl ChromelessWindowConfig {
    /// Build `winit` window attributes for a bare viewport canvas with zero browser UI chrome.
    pub fn to_winit_attributes(&self) -> WindowAttributes {
        WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(self.width, self.height))
            .with_decorations(self.decorations)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewportMode {
    Headless,
    Attached {
        window_id: u64,
        width: u32,
        height: u32,
    },
}

/// Surface presentation driver so attach/detach and live frame presentation can run
/// against either a real `winit` window surface or a headless test driver in CI.
pub trait SurfaceDriver {
    fn open(&mut self, config: &ChromelessWindowConfig) -> Result<u64, PaintError>;
    fn present(&mut self, window_id: u64, frame: &RenderedFrame) -> Result<(), PaintError>;
    fn resize(&mut self, window_id: u64, width: u32, height: u32) -> Result<(), PaintError>;
    fn close(&mut self, window_id: u64) -> Result<(), PaintError>;
}

/// Manages mid-session attach/detach of a chromeless viewport on a live tab
/// without reloading or discarding `SimDocument` state.
pub struct ViewportHost<D: SurfaceDriver> {
    driver: D,
    backend: PaintBackend,
    mode: ViewportMode,
    presented_frames: u64,
}

impl<D: SurfaceDriver> ViewportHost<D> {
    pub fn new(driver: D, backend: PaintBackend) -> Self {
        Self {
            driver,
            backend,
            mode: ViewportMode::Headless,
            presented_frames: 0,
        }
    }

    pub fn mode(&self) -> &ViewportMode {
        &self.mode
    }

    pub fn is_attached(&self) -> bool {
        matches!(self.mode, ViewportMode::Attached { .. })
    }

    pub const fn presented_frames(&self) -> u64 {
        self.presented_frames
    }

    pub fn driver(&self) -> &D {
        &self.driver
    }

    pub fn attach(
        &mut self,
        doc: &mut SimDocument,
        config: ChromelessWindowConfig,
    ) -> Result<u64, PaintError> {
        if let ViewportMode::Attached { window_id, .. } = self.mode {
            return Ok(window_id);
        }
        let window_id = self.driver.open(&config)?;
        self.mode = ViewportMode::Attached {
            window_id,
            width: config.width,
            height: config.height,
        };
        self.present_frame(doc)?;
        Ok(window_id)
    }

    pub fn present_frame(&mut self, doc: &mut SimDocument) -> Result<(), PaintError> {
        let ViewportMode::Attached { window_id, .. } = self.mode else {
            return Ok(()); // Headless mode: lazy paint skips rasterization entirely
        };
        let frame = render_rgba(doc, self.backend)?;
        self.driver.present(window_id, &frame)?;
        self.presented_frames += 1;
        Ok(())
    }

    pub fn resize(
        &mut self,
        doc: &mut SimDocument,
        width: u32,
        height: u32,
    ) -> Result<(), PaintError> {
        if width == 0 || height == 0 {
            return Err(PaintError::InvalidDimensions { width, height });
        }
        let mut vp = doc.base().get_viewport();
        vp.window_size = (width, height);
        doc.base_mut().set_viewport(vp);
        doc.resolve();

        if let ViewportMode::Attached { window_id, .. } = self.mode {
            self.driver.resize(window_id, width, height)?;
            self.mode = ViewportMode::Attached {
                window_id,
                width,
                height,
            };
            self.present_frame(doc)?;
        }
        Ok(())
    }

    pub fn detach(&mut self) -> Result<(), PaintError> {
        if let ViewportMode::Attached { window_id, .. } = self.mode {
            self.driver.close(window_id)?;
            self.mode = ViewportMode::Headless;
        }
        Ok(())
    }
}

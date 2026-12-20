//! Per-browser emulation profiles (`--profile chrome|firefox|webkit`) and desktop,
//! tablet, and mobile device descriptors (`--device desktop-chrome|iphone-15|pixel-8|ipad-air|ipad-pro|galaxy-tab`).

use farsite_proto::{BrowserProfile, EmulateConfig};

#[derive(Debug, Clone)]
pub struct ResolvedProfile {
    pub viewport: (u32, u32),
    pub dpr: f32,
    pub is_mobile: bool,
    pub has_touch: bool,
    pub landscape: bool,
    pub color_scheme: String,
    pub reduced_motion: bool,
    pub prefers_contrast: String,
    pub forced_colors: String,
    pub media: String,
    pub cpu_throttle: f32,
    pub user_agent: String,
    pub locale: String,
    pub timezone: Option<String>,
    pub granted_permissions: Vec<String>,
}

impl ResolvedProfile {
    pub fn from_options(
        profile: Option<BrowserProfile>,
        device: Option<&str>,
        default_viewport: (u32, u32),
    ) -> Self {
        let mut resolved = match device.map(|d| d.trim().to_ascii_lowercase()).as_deref() {
            Some("iphone-15" | "iphone15" | "iphone") => Self {

                viewport: (393, 852),
                dpr: 3.0,
                is_mobile: true,
                has_touch: true,
                landscape: false,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            Some("pixel-8" | "pixel8" | "android") => Self {

                viewport: (412, 915),
                dpr: 2.625,
                is_mobile: true,
                has_touch: true,
                landscape: false,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            Some("ipad-air" | "ipad") => Self {

                viewport: (820, 1180),
                dpr: 2.0,
                is_mobile: true,
                has_touch: true,
                landscape: false,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            Some("ipad-pro") => Self {

                viewport: (1024, 1366),
                dpr: 2.0,
                is_mobile: true,
                has_touch: true,
                landscape: false,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            Some("galaxy-tab" | "android-tablet" | "tablet") => Self {

                viewport: (800, 1280),
                dpr: 2.0,
                is_mobile: true,
                has_touch: true,
                landscape: false,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (Linux; Android 14; SM-X910) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            Some("desktop-firefox" | "firefox") => {
                Self::for_profile(BrowserProfile::Firefox, default_viewport)
            }
            Some("desktop-webkit" | "webkit" | "safari") => {
                Self::for_profile(BrowserProfile::Webkit, default_viewport)
            }
            _ => Self::for_profile(profile.unwrap_or(BrowserProfile::Chrome), default_viewport),
        };

        if let Some(p) = profile
            && device.is_none()
        {
            resolved = Self::for_profile(p, default_viewport);
        }
        resolved
    }

    pub fn with_landscape(mut self, landscape: bool) -> Self {
        if landscape {
            self.set_landscape(true);
        }
        self
    }

    pub fn set_landscape(&mut self, landscape: bool) {
        self.landscape = landscape;
        let (w, h) = self.viewport;
        if (landscape && h > w) || (!landscape && w > h && self.is_mobile) {
            self.viewport = (h, w);
        }
    }

    pub fn for_profile(profile: BrowserProfile, viewport: (u32, u32)) -> Self {
        match profile {
            BrowserProfile::Chrome => Self {

                viewport,
                dpr: 1.0,
                is_mobile: false,
                has_touch: false,
                landscape: viewport.0 >= viewport.1,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            BrowserProfile::Firefox => Self {

                viewport,
                dpr: 1.0,
                is_mobile: false,
                has_touch: false,
                landscape: viewport.0 >= viewport.1,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:133.0) Gecko/20100101 Firefox/133.0".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
            BrowserProfile::Webkit => Self {

                viewport,
                dpr: 2.0,
                is_mobile: false,
                has_touch: false,
                landscape: viewport.0 >= viewport.1,
                color_scheme: "light".into(),
                reduced_motion: false,
                prefers_contrast: "no-preference".into(),
                forced_colors: "none".into(),
                media: "screen".into(),
                cpu_throttle: 1.0,
                user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
            },
        }
    }

    pub fn to_emulate_config(&self) -> EmulateConfig {
        EmulateConfig {
            device: None,
            viewport: Some(self.viewport),
            dpr: Some(self.dpr),
            is_mobile: Some(self.is_mobile),
            has_touch: Some(self.has_touch),
            user_agent: Some(self.user_agent.clone()),
            locale: Some(self.locale.clone()),
            timezone: self.timezone.clone(),
            geolocation: None,
            offline: None,
            landscape: Some(self.landscape),
            color_scheme: Some(self.color_scheme.clone()),
            reduced_motion: Some(self.reduced_motion),
            throttle: None,
            grant_permissions: self.granted_permissions.clone(),
            prefers_contrast: Some(self.prefers_contrast.clone()),
            forced_colors: Some(self.forced_colors.clone()),
            clear_permissions: false,
            media: Some(self.media.clone()),
            cpu_throttle: (self.cpu_throttle > 1.0).then_some(self.cpu_throttle),
        }
    }
}

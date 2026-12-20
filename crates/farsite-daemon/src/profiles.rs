//! Per-browser emulation profiles (`--profile chrome|firefox|webkit`) and desktop,
//! tablet, and mobile device descriptors (`--device desktop-chrome|iphone-15|pixel-8|ipad-air|ipad-pro|galaxy-tab`).

use farsite_proto::{BrowserProfile, EmulateConfig};

const DEVICE_PRESETS: &[&str] = &[
    "iphone-15",
    "iphone-15-pro",
    "iphone-16",
    "pixel-8",
    "pixel-9",
    "ipad-air",
    "ipad-pro",
    "galaxy-tab",
    "desktop-chrome",
    "desktop-safari",
    "desktop-firefox",
];

pub fn supported_device_presets() -> &'static [&'static str] {
    DEVICE_PRESETS
}

pub fn resolve_device_preset(name: &str) -> Option<ResolvedProfile> {
    resolve_device_preset_with_viewport(name, (1280, 800))
}

fn resolve_device_preset_with_viewport(
    name: &str,
    default_viewport: (u32, u32),
) -> Option<ResolvedProfile> {
    let profile = match normalize_device_preset(name).as_str() {
        "iphone-15" | "iphone15" | "iphone" => mobile_profile(
            (393, 852), 3.0,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        ),
        "iphone-15-pro" | "iphone15-pro" => mobile_profile(
            (393, 852), 3.0,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        ),
        "iphone-16" | "iphone16" => mobile_profile(
            (393, 852), 3.0,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1",
        ),
        "pixel-8" | "pixel8" | "android" => mobile_profile(
            (412, 915), 2.625,
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
        ),
        "pixel-9" | "pixel9" => mobile_profile(
            (412, 915), 2.625,
            "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
        ),
        "ipad-air" | "ipad" => mobile_profile(
            (820, 1180), 2.0,
            "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        ),
        "ipad-pro" => mobile_profile(
            (1024, 1366), 2.0,
            "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        ),
        "galaxy-tab" | "android-tablet" | "tablet" => mobile_profile(
            (800, 1280), 2.0,
            "Mozilla/5.0 (Linux; Android 14; SM-X910) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        ),
        "desktop-chrome" | "chrome" => {
            ResolvedProfile::for_profile(BrowserProfile::Chrome, default_viewport)
        }
        "desktop-safari" | "desktop-webkit" | "safari" | "webkit" => {
            ResolvedProfile::for_profile(BrowserProfile::Webkit, default_viewport)
        }
        "desktop-firefox" | "firefox" => {
            ResolvedProfile::for_profile(BrowserProfile::Firefox, default_viewport)
        }
        _ => return None,
    };
    Some(profile)
}

fn normalize_device_preset(name: &str) -> String {
    let mut normalized = String::new();
    let mut separator = false;
    for character in name.trim().chars() {
        if character.is_ascii_whitespace() || character == '_' || character == '-' {
            separator = !normalized.is_empty();
        } else {
            if separator {
                normalized.push('-');
                separator = false;
            }
            normalized.push(character.to_ascii_lowercase());
        }
    }
    normalized
}

fn mobile_profile(viewport: (u32, u32), dpr: f32, user_agent: &str) -> ResolvedProfile {
    ResolvedProfile {
        viewport,
        dpr,
        is_mobile: true,
        has_touch: true,
        landscape: false,
        color_scheme: "light".into(),
        reduced_motion: false,
        prefers_contrast: "no-preference".into(),
        forced_colors: "none".into(),
        media: "screen".into(),
        cpu_throttle: 1.0,
        user_agent: user_agent.into(),
        locale: "en-US".into(),
        timezone: None,
        granted_permissions: Vec::new(),
    }
}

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
        device
            .and_then(|name| resolve_device_preset_with_viewport(name, default_viewport))
            .unwrap_or_else(|| Self::for_profile(profile.unwrap_or(BrowserProfile::Chrome), default_viewport))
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

#[cfg(test)]
mod tests {
    use super::{resolve_device_preset, supported_device_presets};

    #[test]
    fn device_preset_names_accept_spaces_underscores_and_case() {
        for name in [
            "iPhone 15", "iphone-15", "iPhone 15 Pro", "iPhone 16", "Pixel 8",
            "Pixel 9", "iPad Air", "iPad Pro", "Galaxy Tab", "Desktop Chrome",
            "Desktop Safari", "Desktop Firefox", " iPhone___15 ",
        ] {
            assert!(resolve_device_preset(name).is_some(), "{name}");
        }
        assert_eq!(supported_device_presets().len(), 11);
    }

    #[test]
    fn unknown_device_preset_is_not_resolved() {
        assert!(resolve_device_preset("unknown device").is_none());
        assert!(resolve_device_preset("").is_none());
    }
}

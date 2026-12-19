//! Per-browser emulation profiles (`--profile chrome|firefox|webkit`) and desktop,
//! tablet, and mobile device descriptors (`--device desktop-chrome|iphone-15|pixel-8|ipad-air|ipad-pro|galaxy-tab`).

use farsite_proto::{BrowserProfile, EmulateConfig};

#[derive(Debug, Clone)]
pub struct ResolvedProfile {
    pub profile: BrowserProfile,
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
    pub sec_ch_ua: Option<String>,
    pub vendor: String,
    pub platform: String,
    pub locale: String,
    pub timezone: Option<String>,
    pub granted_permissions: Vec<String>,
    pub ua_css: &'static str,
}

const CHROME_UA_CSS: &str = r#"
button, input, select, textarea { font-family: system-ui, -apple-system, sans-serif; }
input, textarea { padding: 2px 4px; border: 1px solid #767676; }
select { display: inline-block; min-width: 80px; min-height: 22px; padding: 2px 4px; border: 1px solid #767676; }
"#;

const FIREFOX_UA_CSS: &str = r#"
button, input, select, textarea { font-family: sans-serif; }
input, textarea { padding: 2px 3px; border: 1px solid #8f8f9d; }
select { display: inline-block; min-width: 80px; min-height: 22px; padding: 2px 3px; border: 1px solid #8f8f9d; }
"#;

const WEBKIT_UA_CSS: &str = r#"
button, input, select, textarea { font-family: -apple-system, Helvetica, sans-serif; }
input, textarea { padding: 2px 4px; border: 1px solid #c7c7cc; }
select { display: inline-block; min-width: 80px; min-height: 22px; padding: 2px 4px; border: 1px solid #c7c7cc; }
"#;

impl ResolvedProfile {
    pub fn from_options(
        profile: Option<BrowserProfile>,
        device: Option<&str>,
        default_viewport: (u32, u32),
    ) -> Self {
        let mut resolved = match device.map(|d| d.trim().to_ascii_lowercase()).as_deref() {
            Some("iphone-15" | "iphone15" | "iphone") => Self {
                profile: profile.unwrap_or(BrowserProfile::Webkit),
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
                sec_ch_ua: None,
                vendor: "Apple Computer, Inc.".into(),
                platform: "iPhone".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: WEBKIT_UA_CSS,
            },
            Some("pixel-8" | "pixel8" | "android") => Self {
                profile: profile.unwrap_or(BrowserProfile::Chrome),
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
                sec_ch_ua: Some("\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"".into()),
                vendor: "Google Inc.".into(),
                platform: "Linux armv81".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: CHROME_UA_CSS,
            },
            Some("ipad-air" | "ipad") => Self {
                profile: profile.unwrap_or(BrowserProfile::Webkit),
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
                sec_ch_ua: None,
                vendor: "Apple Computer, Inc.".into(),
                platform: "iPad".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: WEBKIT_UA_CSS,
            },
            Some("ipad-pro") => Self {
                profile: profile.unwrap_or(BrowserProfile::Webkit),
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
                sec_ch_ua: None,
                vendor: "Apple Computer, Inc.".into(),
                platform: "iPad".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: WEBKIT_UA_CSS,
            },
            Some("galaxy-tab" | "android-tablet" | "tablet") => Self {
                profile: profile.unwrap_or(BrowserProfile::Chrome),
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
                sec_ch_ua: Some("\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"".into()),
                vendor: "Google Inc.".into(),
                platform: "Linux armv81".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: CHROME_UA_CSS,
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

    pub fn with_granted_permissions(mut self, perms: &[String]) -> Self {
        for p in perms {
            let norm = p.trim().to_ascii_lowercase();
            if !norm.is_empty() && !self.granted_permissions.contains(&norm) {
                self.granted_permissions.push(norm);
            }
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
                profile,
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
                sec_ch_ua: Some("\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"".into()),
                vendor: "Google Inc.".into(),
                platform: "MacIntel".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: CHROME_UA_CSS,
            },
            BrowserProfile::Firefox => Self {
                profile,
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
                sec_ch_ua: None,
                vendor: String::new(),
                platform: "MacIntel".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: FIREFOX_UA_CSS,
            },
            BrowserProfile::Webkit => Self {
                profile,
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
                sec_ch_ua: None,
                vendor: "Apple Computer, Inc.".into(),
                platform: "MacIntel".into(),
                locale: "en-US".into(),
                timezone: None,
                granted_permissions: Vec::new(),
                ua_css: WEBKIT_UA_CSS,
            },
        }
    }

    pub fn to_emulate_config(&self) -> EmulateConfig {
        EmulateConfig {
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

    pub fn apply_emulate(&mut self, cfg: &EmulateConfig) {
        if let Some(vp) = cfg.viewport {
            self.viewport = vp;
        }
        if let Some(dpr) = cfg.dpr {
            self.dpr = dpr;
        }
        if let Some(m) = cfg.is_mobile {
            self.is_mobile = m;
        }
        if let Some(t) = cfg.has_touch {
            self.has_touch = t;
        }
        if let Some(l) = cfg.landscape {
            self.set_landscape(l);
        }
        if let Some(ref cs) = cfg.color_scheme {
            self.color_scheme = cs.to_ascii_lowercase();
        }
        if let Some(rm) = cfg.reduced_motion {
            self.reduced_motion = rm;
        }
        if let Some(ref pc) = cfg.prefers_contrast {
            self.prefers_contrast = pc.to_ascii_lowercase();
        }
        if let Some(ref fc) = cfg.forced_colors {
            self.forced_colors = fc.to_ascii_lowercase();
        }
        if let Some(ref media) = cfg.media {
            self.media = media.to_ascii_lowercase();
        }
        if let Some(rate) = cfg.cpu_throttle {
            self.cpu_throttle = rate.max(1.0);
        }
        if cfg.clear_permissions {
            self.granted_permissions.clear();
        }
        if let Some(ref ua) = cfg.user_agent {
            self.user_agent = ua.clone();
        }
        if let Some(ref loc) = cfg.locale {
            self.locale = loc.clone();
        }
        if let Some(ref tz) = cfg.timezone {
            self.timezone = Some(tz.clone());
        }
        for p in &cfg.grant_permissions {
            let norm = p.trim().to_ascii_lowercase();
            if !norm.is_empty() && !self.granted_permissions.contains(&norm) {
                self.granted_permissions.push(norm);
            }
        }
    }

    pub fn http_headers(&self) -> Vec<(String, String)> {
        let mut hdrs = vec![
            ("User-Agent".to_string(), self.user_agent.clone()),
            ("Accept-Language".to_string(), format!("{},en;q=0.9", self.locale)),
        ];
        if let Some(ref ch) = self.sec_ch_ua {
            hdrs.push(("Sec-CH-UA".to_string(), ch.clone()));
            hdrs.push((
                "Sec-CH-UA-Mobile".to_string(),
                if self.is_mobile { "?1" } else { "?0" }.to_string(),
            ));
        }
        hdrs
    }

    /// Generate JS snippet applying profile globals (`window.chrome`, `navigator.buildID`,
    /// `window.webkit`, `navigator.userAgent`, `window.devicePixelRatio`, `screen.orientation`,
    /// and `window.matchMedia` including orientation, pointer, color-scheme, and reduced-motion).
    pub fn bootstrap_js(&self) -> String {
        let ua = serde_json::to_string(&self.user_agent).unwrap_or_else(|_| "\"\"".into());
        let vendor = serde_json::to_string(&self.vendor).unwrap_or_else(|_| "\"\"".into());
        let platform = serde_json::to_string(&self.platform).unwrap_or_else(|_| "\"\"".into());
        let locale = serde_json::to_string(&self.locale).unwrap_or_else(|_| "\"en-US\"".into());
        let scheme = serde_json::to_string(&self.color_scheme).unwrap_or_else(|_| "\"light\"".into());
        let contrast =
            serde_json::to_string(&self.prefers_contrast).unwrap_or_else(|_| "\"no-preference\"".into());
        let forced = serde_json::to_string(&self.forced_colors).unwrap_or_else(|_| "\"none\"".into());
        let media = serde_json::to_string(&self.media).unwrap_or_else(|_| "\"screen\"".into());
        let cpu_throttle = self.cpu_throttle;
        let granted_perms =
            serde_json::to_string(&self.granted_permissions).unwrap_or_else(|_| "[]".into());
        let (w, h) = self.viewport;
        let dpr = self.dpr;
        let is_landscape = w >= h;
        let orient_type = if is_landscape {
            "landscape-primary"
        } else {
            "portrait-primary"
        };
        let orient_angle = if is_landscape { 90 } else { 0 };
        let max_touch = if self.has_touch { 5 } else { 0 };
        let engine_globals = match self.profile {
            BrowserProfile::Chrome => {
                "globalThis.chrome = { runtime: {}, app: { isInstalled: false } }; delete globalThis.webkit; delete globalThis.navigator.buildID;"
            }
            BrowserProfile::Firefox => {
                "delete globalThis.chrome; delete globalThis.webkit; globalThis.navigator.buildID = '20181001000000';"
            }
            BrowserProfile::Webkit => {
                "delete globalThis.chrome; delete globalThis.navigator.buildID; globalThis.webkit = { messageHandlers: {} };"
            }
        };

        format!(
            r#"(function() {{
                globalThis.navigator = globalThis.navigator || {{}};
                globalThis.navigator.userAgent = {ua};
                globalThis.navigator.vendor = {vendor};
                globalThis.navigator.platform = {platform};
                globalThis.navigator.language = {locale};
                globalThis.navigator.languages = [{locale}];
                globalThis.navigator.maxTouchPoints = {max_touch};
                globalThis.navigator.webdriver = false;
                const __farsiteGrantedPerms = new Set({granted_perms});
                globalThis.navigator.permissions = {{
                    query: function(desc) {{
                        const name = String((desc && desc.name) || "").toLowerCase();
                        const state = __farsiteGrantedPerms.has(name) ? "granted" : "prompt";
                        return Promise.resolve({{ name, state, onchange: null }});
                    }}
                }};
                globalThis.innerWidth = {w};
                globalThis.innerHeight = {h};
                globalThis.devicePixelRatio = {dpr};
                globalThis.screen = Object.assign(globalThis.screen || {{}}, {{
                    width: {w},
                    height: {h},
                    orientation: {{ type: "{orient_type}", angle: {orient_angle} }}
                }});
                globalThis.matchMedia = function(q) {{
                    const s = String(q || "").toLowerCase();
                    let matches = false;
                    const maxM = s.match(/max-width:\s*(\d+)px/);
                    const minM = s.match(/min-width:\s*(\d+)px/);
                    if (maxM) matches = {w} <= Number(maxM[1]);
                    else if (minM) matches = {w} >= Number(minM[1]);
                    else if (s.includes("orientation: landscape")) matches = {is_land};
                    else if (s.includes("orientation: portrait")) matches = {is_port};
                    else if (s.includes("prefers-color-scheme: dark")) matches = ({scheme} === "dark");
                    else if (s.includes("prefers-color-scheme: light")) matches = ({scheme} !== "dark");
                    else if (s.includes("prefers-reduced-motion: reduce")) matches = {is_reduced};
                    else if (s.includes("prefers-contrast: more")) matches = ({contrast} === "more");
                    else if (s.includes("prefers-contrast: less")) matches = ({contrast} === "less");
                    else if (s.includes("forced-colors: active")) matches = ({forced} === "active");
                    else if (s.trim() === "print" || s.trim() === "screen") matches = (s.trim() === {media});
                    else if (s.includes("pointer: coarse")) matches = {is_touch};
                    else if (s.includes("pointer: fine")) matches = {is_fine};
                    return {{ matches, media: String(q || ""), addEventListener: function(){{}}, removeEventListener: function(){{}} }};
                }};
                globalThis.__farsiteCpuThrottle = {cpu_throttle};
                {engine_globals}
            }})();"#,
            is_land = if is_landscape { "true" } else { "false" },
            is_port = if is_landscape { "false" } else { "true" },
            is_reduced = if self.reduced_motion { "true" } else { "false" },
            is_touch = if self.has_touch { "true" } else { "false" },
            is_fine = if self.has_touch { "false" } else { "true" },
        )
    }
}

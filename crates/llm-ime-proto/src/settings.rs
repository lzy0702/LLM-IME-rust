use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{ModelCatalog, ProtoError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PunctStyle {
    #[default]
    Full,
    Half,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CharsetMode {
    #[default]
    Off,
    Simplified,
    Traditional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageKeySettings {
    pub comma_period: bool,
    pub minus_equal: bool,
    pub brackets: bool,
    pub page_up_down: bool,
}

impl Default for PageKeySettings {
    fn default() -> Self {
        Self {
            comma_period: true,
            minus_equal: true,
            brackets: false,
            page_up_down: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendSettings {
    pub page_size: u8,
    pub font_size: u8,
    pub page_keys: PageKeySettings,
    pub camel_case_english: bool,
    pub punct_style: PunctStyle,
    pub charset: CharsetMode,
}

impl Default for FrontendSettings {
    fn default() -> Self {
        Self {
            page_size: 9,
            font_size: 14,
            page_keys: PageKeySettings::default(),
            camel_case_english: false,
            punct_style: PunctStyle::Full,
            charset: CharsetMode::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FrontendSettingsPatch {
    pub fuzzy: Option<bool>,
    pub jianpin: Option<bool>,
    pub auto_correct: Option<bool>,
    pub shuangpin: Option<bool>,
    pub camel_case_english: Option<bool>,
    pub charset: Option<CharsetMode>,
    pub punct_style: Option<PunctStyle>,
    pub page_size: Option<u8>,
    pub font_size: Option<u8>,
    pub page_keys: Option<PageKeySettings>,
}

impl FrontendSettings {
    pub fn from_json_strict(input: &str) -> Result<Self, ProtoError> {
        let root: serde_json::Value =
            serde_json::from_str(input).map_err(|e| ProtoError::InvalidJson(e.to_string()))?;
        let root_obj = root
            .as_object()
            .ok_or_else(|| ProtoError::InvalidJson("response is not a JSON object".into()))?;

        if let Some(error) = root_obj.get("error").and_then(|v| v.as_str())
            && !error.is_empty()
        {
            return Err(ProtoError::BackendError(error.to_string()));
        }

        let object = match root_obj.get("settings") {
            Some(v) => v.as_object().ok_or_else(|| {
                ProtoError::InvalidSetting("backend settings is not a JSON object".into())
            })?,
            None => root_obj,
        };

        let mut settings = Self::default();
        settings.page_size = read_bounded_u8(object, "pageSize", settings.page_size, 1, 9)?;
        settings.font_size = read_bounded_u8(object, "fontSize", settings.font_size, 8, 32)?;

        if let Some(page_keys_val) = object.get("pageKeys") {
            let pk = page_keys_val.as_object().ok_or_else(|| {
                ProtoError::InvalidSetting("pageKeys is not a JSON object".into())
            })?;
            settings.page_keys.page_up_down =
                read_bool(pk, "pageUpDown", settings.page_keys.page_up_down)?;
            settings.page_keys.minus_equal =
                read_bool(pk, "minusEqual", settings.page_keys.minus_equal)?;
            settings.page_keys.comma_period =
                read_bool(pk, "commaPeriod", settings.page_keys.comma_period)?;
            settings.page_keys.brackets = read_bool(pk, "brackets", settings.page_keys.brackets)?;
        }

        if let Some(camel) = object.get("camelCaseEnglish") {
            match camel {
                serde_json::Value::Bool(b) => settings.camel_case_english = *b,
                serde_json::Value::Null => {}
                _ => {
                    return Err(ProtoError::InvalidSetting(
                        "camelCaseEnglish is not boolean".into(),
                    ));
                }
            }
        }

        if let Some(style) = object.get("punctStyle") {
            let s = style
                .as_str()
                .ok_or_else(|| ProtoError::InvalidSetting("punctStyle is not a string".into()))?;
            settings.punct_style = match s {
                "full" => PunctStyle::Full,
                "half" => PunctStyle::Half,
                "auto" => PunctStyle::Auto,
                _ => {
                    return Err(ProtoError::InvalidSetting(format!(
                        "unknown punctStyle: {s}"
                    )));
                }
            };
        }

        if let Some(charset) = object.get("charset") {
            let s = charset
                .as_str()
                .ok_or_else(|| ProtoError::InvalidSetting("charset is not a string".into()))?;
            settings.charset = match s {
                "off" => CharsetMode::Off,
                "simplified" => CharsetMode::Simplified,
                "traditional" => CharsetMode::Traditional,
                _ => {
                    return Err(ProtoError::InvalidSetting(format!("unknown charset: {s}")));
                }
            };
        }

        Ok(settings)
    }
}

fn read_bounded_u8(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    fallback: u8,
    min: u8,
    max: u8,
) -> Result<u8, ProtoError> {
    let Some(value) = obj.get(name) else {
        return Ok(fallback);
    };
    let parsed = value.as_u64().ok_or_else(|| {
        ProtoError::InvalidSetting(format!("{name} is not an unsigned integer"))
    })?;
    if parsed < u64::from(min) || parsed > u64::from(max) {
        return Err(ProtoError::InvalidSetting(format!(
            "{name} value {parsed} out of range {min}..={max}"
        )));
    }
    Ok(parsed as u8)
}

fn read_bool(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    fallback: bool,
) -> Result<bool, ProtoError> {
    match obj.get(name) {
        None => Ok(fallback),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ProtoError::InvalidSetting(format!("{name} is not boolean"))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DevicePreference {
    #[default]
    Auto,
    Cpu,
    IGpu,
    Npu,
    DGpu,
}

impl DevicePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::IGpu => "igpu",
            Self::Npu => "npu",
            Self::DGpu => "dgpu",
        }
    }
}

/// Canonical device preference; legacy aliases `cuda -> DGpu`, `gpu|vulkan|metal -> IGpu`.
pub fn normalize_device_preference(raw: &str) -> Option<DevicePreference> {
    match raw.to_ascii_lowercase().as_str() {
        "auto" => Some(DevicePreference::Auto),
        "cpu" => Some(DevicePreference::Cpu),
        "igpu" | "gpu" | "vulkan" | "metal" => Some(DevicePreference::IGpu),
        "npu" => Some(DevicePreference::Npu),
        "dgpu" | "cuda" => Some(DevicePreference::DGpu),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendSettings {
    pub fuzzy: bool,
    pub jianpin: bool,
    pub auto_correct: bool,
    pub shuangpin: bool,
    pub camel_case_english: bool,
    pub charset: CharsetMode,
    pub punct_style: PunctStyle,
    pub page_size: u8,
    pub font_size: u8,
    pub page_keys: PageKeySettings,
    pub device: DevicePreference,
    pub model: String,
    pub context_size: u32,
    pub context_slots: u8,
}

impl Default for BackendSettings {
    fn default() -> Self {
        Self {
            fuzzy: false,
            jianpin: true,
            auto_correct: true,
            shuangpin: false,
            camel_case_english: false,
            charset: CharsetMode::Simplified,
            punct_style: PunctStyle::Full,
            page_size: 9,
            font_size: 14,
            page_keys: PageKeySettings::default(),
            device: DevicePreference::Auto,
            model: String::new(),
            context_size: 4096,
            context_slots: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PageKeySettingsPatch {
    pub comma_period: Option<bool>,
    pub minus_equal: Option<bool>,
    pub brackets: Option<bool>,
    pub page_up_down: Option<bool>,
}

impl From<PageKeySettings> for PageKeySettingsPatch {
    fn from(keys: PageKeySettings) -> Self {
        Self {
            comma_period: Some(keys.comma_period),
            minus_equal: Some(keys.minus_equal),
            brackets: Some(keys.brackets),
            page_up_down: Some(keys.page_up_down),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BackendSettingsPatch {
    pub fuzzy: Option<bool>,
    pub jianpin: Option<bool>,
    pub auto_correct: Option<bool>,
    pub shuangpin: Option<bool>,
    pub camel_case_english: Option<bool>,
    pub charset: Option<CharsetMode>,
    pub punct_style: Option<PunctStyle>,
    pub page_size: Option<u8>,
    pub font_size: Option<u8>,
    pub page_keys: Option<PageKeySettingsPatch>,
    pub device: Option<DevicePreference>,
    pub model: Option<String>,
    pub context_size: Option<u32>,
    pub context_slots: Option<u8>,
}

impl BackendSettings {
    pub fn to_frontend_settings(&self) -> FrontendSettings {
        FrontendSettings {
            page_size: self.page_size,
            font_size: self.font_size,
            page_keys: self.page_keys,
            camel_case_english: self.camel_case_english,
            punct_style: self.punct_style,
            charset: self.charset,
        }
    }

    pub fn apply_frontend_patch(&mut self, patch: &FrontendSettingsPatch) {
        if let Some(v) = patch.fuzzy {
            self.fuzzy = v;
        }
        if let Some(v) = patch.jianpin {
            self.jianpin = v;
        }
        if let Some(v) = patch.auto_correct {
            self.auto_correct = v;
        }
        if let Some(v) = patch.shuangpin {
            self.shuangpin = v;
        }
        if let Some(v) = patch.camel_case_english {
            self.camel_case_english = v;
        }
        if let Some(v) = patch.charset {
            self.charset = v;
        }
        if let Some(v) = patch.punct_style {
            self.punct_style = v;
        }
        if let Some(v) = patch.page_size {
            self.page_size = v.clamp(1, 9);
        }
        if let Some(v) = patch.font_size {
            self.font_size = v.clamp(8, 32);
        }
        if let Some(v) = patch.page_keys {
            self.page_keys = v;
        }
    }

    pub fn apply_backend_patch(&mut self, patch: &BackendSettingsPatch) {
        if let Some(v) = patch.fuzzy {
            self.fuzzy = v;
        }
        if let Some(v) = patch.jianpin {
            self.jianpin = v;
        }
        if let Some(v) = patch.auto_correct {
            self.auto_correct = v;
        }
        if let Some(v) = patch.shuangpin {
            self.shuangpin = v;
        }
        if let Some(v) = patch.camel_case_english {
            self.camel_case_english = v;
        }
        if let Some(v) = patch.charset {
            self.charset = v;
        }
        if let Some(v) = patch.punct_style {
            self.punct_style = v;
        }
        if let Some(v) = patch.page_size {
            self.page_size = v.clamp(1, 9);
        }
        if let Some(v) = patch.font_size {
            self.font_size = v.clamp(8, 32);
        }
        if let Some(pk) = patch.page_keys {
            if let Some(v) = pk.comma_period {
                self.page_keys.comma_period = v;
            }
            if let Some(v) = pk.minus_equal {
                self.page_keys.minus_equal = v;
            }
            if let Some(v) = pk.brackets {
                self.page_keys.brackets = v;
            }
            if let Some(v) = pk.page_up_down {
                self.page_keys.page_up_down = v;
            }
        }
        if let Some(v) = patch.device {
            self.device = v;
        }
        if let Some(ref v) = patch.model {
            self.model = v.clone();
        }
        if let Some(v) = patch.context_size {
            self.context_size = v.clamp(1024, 8192);
        }
        if let Some(v) = patch.context_slots {
            self.context_slots = v.clamp(1, 8);
        }
    }

    pub fn load_lenient(path: &Path, env_lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = env_defaults(&env_lookup);
        let Ok(raw) = fs::read_to_string(path) else {
            return settings;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return settings;
        };
        let Some(obj) = value.as_object() else {
            return settings;
        };

        settings.fuzzy = read_bool_lenient(obj, "fuzzy", settings.fuzzy);
        settings.jianpin = read_bool_lenient(obj, "jianpin", settings.jianpin);
        settings.auto_correct = read_bool_lenient(obj, "autoCorrect", settings.auto_correct);
        settings.shuangpin = read_bool_lenient(obj, "shuangpin", settings.shuangpin);
        settings.camel_case_english =
            read_bool_lenient(obj, "camelCaseEnglish", settings.camel_case_english);
        settings.charset = read_charset_lenient(obj, settings.charset);
        settings.punct_style = read_punct_lenient(obj, settings.punct_style);

        if let Some(n) = numeric_i64(obj.get("pageSize")) {
            settings.page_size = clamp_i64(n, 1, 9) as u8;
        }
        if let Some(n) = numeric_i64(obj.get("fontSize")) {
            settings.font_size = clamp_i64(n, 8, 32) as u8;
        }
        if let Some(n) = numeric_i64(obj.get("contextSize")) {
            settings.context_size = clamp_i64(n, 1024, 8192) as u32;
        }
        if let Some(n) = numeric_i64(obj.get("contextSlots")) {
            settings.context_slots = clamp_i64(n, 1, 8) as u8;
        }
        if let Some(dev) = obj
            .get("device")
            .and_then(|v| v.as_str())
            .and_then(normalize_device_preference)
        {
            settings.device = dev;
        }
        // Empty string is valid for `model`: it clears any override and falls back to package default.
        if let Some(model_str) = obj.get("model").and_then(|v| v.as_str()) {
            settings.model = model_str.to_string();
        }
        if let Some(pk) = obj.get("pageKeys").and_then(|v| v.as_object()) {
            settings.page_keys.comma_period =
                read_bool_lenient(pk, "commaPeriod", settings.page_keys.comma_period);
            settings.page_keys.minus_equal =
                read_bool_lenient(pk, "minusEqual", settings.page_keys.minus_equal);
            settings.page_keys.brackets =
                read_bool_lenient(pk, "brackets", settings.page_keys.brackets);
            settings.page_keys.page_up_down =
                read_bool_lenient(pk, "pageUpDown", settings.page_keys.page_up_down);
        }

        settings
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), ProtoError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| ProtoError::Io(e.to_string()))?;
        }
        let mut body =
            serde_json::to_string(self).map_err(|e| ProtoError::InvalidJson(e.to_string()))?;
        body.push('\n');

        let mut tmp_os = OsString::from(path.as_os_str());
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);

        fs::write(&tmp_path, body.as_bytes()).map_err(|e| ProtoError::Io(e.to_string()))?;
        fs::rename(&tmp_path, path).map_err(|e| ProtoError::Io(e.to_string()))?;
        Ok(())
    }
}

impl BackendSettingsPatch {
    pub fn validate_http_strict(
        body: &serde_json::Value,
        catalog: Option<&ModelCatalog>,
    ) -> Result<Self, String> {
        let obj = body
            .as_object()
            .ok_or_else(|| "请求体必须是 JSON 对象".to_string())?;

        let mut patch = Self {
            fuzzy: read_strict_bool(obj, "fuzzy")?,
            jianpin: read_strict_bool(obj, "jianpin")?,
            auto_correct: read_strict_bool(obj, "autoCorrect")?,
            shuangpin: read_strict_bool(obj, "shuangpin")?,
            camel_case_english: read_strict_bool(obj, "camelCaseEnglish")?,
            ..Self::default()
        };

        if let Some(val) = obj.get("charset") {
            let s = val.as_str().unwrap_or("");
            patch.charset = Some(match s {
                "off" => CharsetMode::Off,
                "simplified" => CharsetMode::Simplified,
                "traditional" => CharsetMode::Traditional,
                _ => return Err("charset 必须是 off/simplified/traditional".to_string()),
            });
        }

        if let Some(val) = obj.get("punctStyle") {
            let s = val.as_str().unwrap_or("");
            patch.punct_style = Some(match s {
                "full" => PunctStyle::Full,
                "half" => PunctStyle::Half,
                "auto" => PunctStyle::Auto,
                _ => return Err("punctStyle 必须是 full/half/auto".to_string()),
            });
        }

        if let Some(val) = obj.get("pageSize") {
            let n = strict_int_in_range(val, 1, 9, "pageSize 必须是 1–9 的整数")?;
            patch.page_size = Some(n as u8);
        }

        if let Some(val) = obj.get("fontSize") {
            let n = strict_int_in_range(val, 8, 32, "fontSize 必须是 8–32 的整数")?;
            patch.font_size = Some(n as u8);
        }

        if let Some(val) = obj.get("contextSize") {
            let n = strict_int_in_range(val, 1024, 8192, "contextSize 必须是 1024–8192 的整数")?;
            patch.context_size = Some(n as u32);
        }

        if let Some(val) = obj.get("contextSlots") {
            let n = strict_int_in_range(val, 1, 8, "contextSlots 必须是 1–8 的整数")?;
            if n != 1 {
                return Err("contextSlots 当前固定为 1：引擎为单序列实现，多槽暂不生效".to_string());
            }
            patch.context_slots = Some(1);
        }

        if let Some(val) = obj.get("device") {
            let s = val.as_str().unwrap_or("");
            patch.device = Some(match s {
                "auto" => DevicePreference::Auto,
                "cpu" => DevicePreference::Cpu,
                "igpu" => DevicePreference::IGpu,
                "npu" => DevicePreference::Npu,
                "dgpu" => DevicePreference::DGpu,
                _ => return Err("device 必须是 auto/cpu/igpu/npu/dgpu".to_string()),
            });
        }

        if let Some(val) = obj.get("model") {
            let Some(s) = val.as_str() else {
                return Err(
                    "model 必须是字符串（模型目录中的文件名；空串 = 清除覆盖、用包默认）"
                        .to_string(),
                );
            };
            if !s.is_empty() {
                if s == "." || s == ".." || s.contains('/') || s.contains('\\') || s.contains(':') {
                    return Err("model 必须是模型目录中的有效文件名".to_string());
                }
                if catalog.is_some_and(|cat| !cat.is_model_id(s)) {
                    return Err(format!("未知模型 ID：{s}"));
                }
            }
            patch.model = Some(s.to_string());
        }

        if let Some(val) = obj.get("pageKeys") {
            let pk = val
                .as_object()
                .ok_or_else(|| "pageKeys 必须是对象".to_string())?;
            let pk_patch = PageKeySettingsPatch {
                comma_period: read_strict_bool_with_label(pk, "commaPeriod", "pageKeys.commaPeriod")?,
                minus_equal: read_strict_bool_with_label(pk, "minusEqual", "pageKeys.minusEqual")?,
                brackets: read_strict_bool_with_label(pk, "brackets", "pageKeys.brackets")?,
                page_up_down: read_strict_bool_with_label(pk, "pageUpDown", "pageKeys.pageUpDown")?,
            };
            patch.page_keys = Some(pk_patch);
        }

        Ok(patch)
    }
}

fn env_defaults(env_lookup: &impl Fn(&str) -> Option<String>) -> BackendSettings {
    let mut s = BackendSettings::default();
    s.fuzzy = env_bool(env_lookup, "LLM_IME_FUZZY", s.fuzzy);
    s.jianpin = env_bool(env_lookup, "LLM_IME_JIANPIN", s.jianpin);
    s.auto_correct = env_bool(env_lookup, "LLM_IME_AUTO_CORRECT", s.auto_correct);
    s.shuangpin = env_bool(env_lookup, "LLM_IME_SHUANGPIN", s.shuangpin);
    s.camel_case_english =
        env_bool(env_lookup, "LLM_IME_CAMEL_CASE_ENGLISH", s.camel_case_english);

    if let Some(mode) = env_lookup("LLM_IME_CHARSET").and_then(|raw| parse_charset_ci(&raw)) {
        s.charset = mode;
    }
    if let Some(style) = env_lookup("LLM_IME_PUNCT_STYLE").and_then(|raw| parse_punct_ci(&raw)) {
        s.punct_style = style;
    }
    if let Some(n) = env_i64(env_lookup, "LLM_IME_PAGE_SIZE") {
        s.page_size = clamp_i64(n, 1, 9) as u8;
    }
    if let Some(n) = env_i64(env_lookup, "LLM_IME_FONT_SIZE") {
        s.font_size = clamp_i64(n, 8, 32) as u8;
    }
    let device = env_lookup("LLM_IME_DEVICE")
        .and_then(|v| normalize_device_preference(&v))
        .or_else(|| env_lookup("LLM_IME_BACKEND").and_then(|v| normalize_device_preference(&v)));
    if let Some(dev) = device {
        s.device = dev;
    }
    let ctx_raw = env_lookup("LLM_IME_CTX")
        .filter(|v| !v.is_empty())
        .or_else(|| env_lookup("LLM_IME_CONTEXT_SIZE").filter(|v| !v.is_empty()));
    if let Some(n) = ctx_raw.and_then(|raw| parse_i64_saturating(&raw)) {
        s.context_size = clamp_i64(n, 1024, 8192) as u32;
    }
    if let Some(n) = env_i64(env_lookup, "LLM_IME_SLOTS") {
        s.context_slots = clamp_i64(n, 1, 8) as u8;
    }
    s
}

fn env_bool(env_lookup: &impl Fn(&str) -> Option<String>, key: &str, fallback: bool) -> bool {
    match env_lookup(key) {
        None => fallback,
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            lower == "1" || lower == "true"
        }
    }
}

fn env_i64(env_lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<i64> {
    let raw = env_lookup(key)?;
    if raw.is_empty() {
        return None;
    }
    parse_i64_saturating(&raw)
}

fn parse_i64_saturating(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = trimmed.parse::<i64>() {
        return Some(v);
    }
    if let Ok(v) = trimmed.parse::<u64>() {
        return Some(v.min(i64::MAX as u64) as i64);
    }
    if let Ok(v) = trimmed.parse::<f64>() {
        return f64_to_i64_saturating(v);
    }
    None
}

fn f64_to_i64_saturating(v: f64) -> Option<i64> {
    if v.is_nan() {
        return None;
    }
    if v >= i64::MAX as f64 {
        Some(i64::MAX)
    } else if v <= i64::MIN as f64 {
        Some(i64::MIN)
    } else {
        Some(v as i64)
    }
}

/// Saturating extraction into `i64` before clamping so oversized integers like
/// `4294967296`, `99999999999999999999`, or `1e30` never wrap to 0 on narrowing.
fn numeric_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    let v = value?;
    if let Some(u) = v.as_u64() {
        return Some(u.min(i64::MAX as u64) as i64);
    }
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    v.as_f64().and_then(f64_to_i64_saturating)
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}

fn read_bool_lenient(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    fallback: bool,
) -> bool {
    let Some(v) = obj.get(name) else {
        return fallback;
    };
    if let Some(b) = v.as_bool() {
        return b;
    }
    if let Some(u) = v.as_u64() {
        return u != 0;
    }
    if let Some(s) = v.as_str() {
        let lower = s.to_ascii_lowercase();
        return lower == "1" || lower == "true";
    }
    fallback
}

fn parse_charset_ci(raw: &str) -> Option<CharsetMode> {
    match raw.to_ascii_lowercase().as_str() {
        "off" => Some(CharsetMode::Off),
        "simplified" => Some(CharsetMode::Simplified),
        "traditional" => Some(CharsetMode::Traditional),
        _ => None,
    }
}

fn parse_punct_ci(raw: &str) -> Option<PunctStyle> {
    match raw.to_ascii_lowercase().as_str() {
        "full" => Some(PunctStyle::Full),
        "half" => Some(PunctStyle::Half),
        "auto" => Some(PunctStyle::Auto),
        _ => None,
    }
}

fn read_charset_lenient(
    obj: &serde_json::Map<String, serde_json::Value>,
    fallback: CharsetMode,
) -> CharsetMode {
    obj.get("charset")
        .and_then(|v| v.as_str())
        .and_then(parse_charset_ci)
        .unwrap_or(fallback)
}

fn read_punct_lenient(
    obj: &serde_json::Map<String, serde_json::Value>,
    fallback: PunctStyle,
) -> PunctStyle {
    obj.get("punctStyle")
        .and_then(|v| v.as_str())
        .and_then(parse_punct_ci)
        .unwrap_or(fallback)
}

fn read_strict_bool(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<Option<bool>, String> {
    read_strict_bool_with_label(obj, name, name)
}

fn read_strict_bool_with_label(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    label: &str,
) -> Result<Option<bool>, String> {
    let Some(val) = obj.get(name) else {
        return Ok(None);
    };
    val.as_bool()
        .map(Some)
        .ok_or_else(|| format!("{label} 必须是布尔值"))
}

fn strict_int_in_range(
    val: &serde_json::Value,
    lo: i64,
    hi: i64,
    err_msg: &str,
) -> Result<i64, String> {
    let parsed = if let Some(i) = val.as_i64() {
        Some(i)
    } else if let Some(u) = val.as_u64() {
        i64::try_from(u).ok()
    } else {
        None
    };
    let Some(n) = parsed else {
        return Err(err_msg.to_string());
    };
    if n < lo || n > hi {
        return Err(err_msg.to_string());
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_frontend_contract() {
        let s = FrontendSettings::default();
        assert_eq!(s.charset, CharsetMode::Off);
        assert_eq!(s.punct_style, PunctStyle::Full);
        assert_eq!(s.page_size, 9);
        assert_eq!(s.font_size, 14);
        assert!(!s.camel_case_english);
        assert_eq!(
            s.page_keys,
            PageKeySettings {
                comma_period: true,
                minus_equal: true,
                brackets: false,
                page_up_down: true,
            }
        );
    }

    #[test]
    fn from_json_strict_accepts_wrapped_settings_and_null_camel_case() {
        let json = r#"{
            "settings": {
                "pageSize": 5,
                "fontSize": 18,
                "pageKeys": {
                    "commaPeriod": false,
                    "minusEqual": true,
                    "brackets": true,
                    "pageUpDown": false
                },
                "camelCaseEnglish": null,
                "punctStyle": "auto",
                "charset": "traditional"
            }
        }"#;
        let parsed = FrontendSettings::from_json_strict(json).unwrap();
        assert_eq!(parsed.page_size, 5);
        assert_eq!(parsed.font_size, 18);
        assert!(!parsed.camel_case_english);
        assert_eq!(parsed.punct_style, PunctStyle::Auto);
        assert_eq!(parsed.charset, CharsetMode::Traditional);
        assert_eq!(
            parsed.page_keys,
            PageKeySettings {
                comma_period: false,
                minus_equal: true,
                brackets: true,
                page_up_down: false,
            }
        );
    }

    #[test]
    fn from_json_strict_accepts_flat_object_and_missing_defaults() {
        let parsed = FrontendSettings::from_json_strict(r#"{"charset":"simplified"}"#).unwrap();
        assert_eq!(parsed.charset, CharsetMode::Simplified);
        assert_eq!(parsed.page_size, 9);
        assert_eq!(parsed.font_size, 14);
        assert_eq!(parsed.punct_style, PunctStyle::Full);
        assert!(!parsed.camel_case_english);
    }

    #[test]
    fn from_json_strict_rejects_out_of_range_and_bad_types() {
        for bad in [
            r#"{"pageSize": 0}"#,
            r#"{"pageSize": 10}"#,
            r#"{"pageSize": -1}"#,
            r#"{"pageSize": 5.0}"#,
            r#"{"pageSize": "5"}"#,
            r#"{"fontSize": 7}"#,
            r#"{"fontSize": 33}"#,
            r#"{"camelCaseEnglish": 1}"#,
            r#"{"camelCaseEnglish": "true"}"#,
            r#"{"punctStyle": "mixed"}"#,
            r#"{"punctStyle": 1}"#,
            r#"{"charset": "big5"}"#,
            r#"{"charset": false}"#,
            r#"{"pageKeys": []}"#,
            r#"{"pageKeys": {"commaPeriod": "yes"}}"#,
            r#"{"settings": "bad"}"#,
            r#"{"error": "boom"}"#,
            r#"[]"#,
            r#"{"unused": "\uD800"}"#,
        ] {
            assert!(
                FrontendSettings::from_json_strict(bad).is_err(),
                "expected error for: {bad}"
            );
        }
    }
}

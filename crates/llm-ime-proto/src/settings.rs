use serde::{Deserialize, Serialize};

use crate::ProtoError;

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

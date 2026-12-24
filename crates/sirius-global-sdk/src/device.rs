//! The device that an SDK identity belongs to.
use serde::{Deserialize, Serialize};

/// Device context of one SDK identity, collected from one real Android device or emulator and
/// kept stable for the identity's lifetime. The SDK fields are the Android SDK common parameters;
/// the `unity_*` fields are Unity `SystemInfo.deviceModel`, `operatingSystem` and
/// `deviceUniqueIdentifier` of the same device, sent in the game-layer PlayerLogin.
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub udid: String,
    pub model: String,
    pub pf_ver: String,
    pub dp: String,
    pub net: String,
    #[serde(default = "default_operators")]
    pub operators: String,
    #[serde(default)]
    pub adid: String,
    pub lang: String,
    pub time_zone: String,
    #[serde(rename = "isRoot")]
    pub is_root: String,
    pub unity_device_model: String,
    pub unity_operating_system: String,
    pub unity_device_id: String,
}
fn default_operators() -> String {
    // CommonUtils.getOperator returns "5" unconditionally in this SDK version.
    "5".into()
}
fn plain(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}
impl Device {
    /// Required values are present, bounded and free of control characters. `adid` may be empty
    /// (the client sends an empty value until an advertising ID is available).
    pub fn validate(&self) -> Result<(), &'static str> {
        let required = [
            &self.udid,
            &self.model,
            &self.pf_ver,
            &self.dp,
            &self.net,
            &self.operators,
            &self.lang,
            &self.time_zone,
            &self.is_root,
            &self.unity_device_model,
            &self.unity_operating_system,
            &self.unity_device_id,
        ];
        if required
            .iter()
            .any(|v| v.trim().is_empty() || !plain(v, 256))
            || !plain(&self.adid, 256)
        {
            return Err("device fields must be nonblank, at most 256 characters and without control characters");
        }
        Ok(())
    }
    /// The common parameters of every SDK request.
    pub(crate) fn parameters(&self) -> [(&'static str, &str); 10] {
        [
            ("udid", &self.udid),
            ("model", &self.model),
            ("pf_ver", &self.pf_ver),
            ("dp", &self.dp),
            ("net", &self.net),
            ("operators", &self.operators),
            ("adid", &self.adid),
            ("lang", &self.lang),
            ("time_zone", &self.time_zone),
            ("isRoot", &self.is_root),
        ]
    }
}

use d2e_core::CoreError;
use serde::Serialize;
use std::fmt;

/// Serializable error returned by every Tauri command, rejected to the
/// frontend as `{ "code": "...", "message": "..." }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    /// Stable machine-readable code, for example `project_not_found`.
    pub code: String,
    /// User-facing message (Chinese, matching the rest of the UI).
    pub message: String,
}

impl ApiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The application state mutex was poisoned by an earlier panic. Commands
    /// surface this as an error instead of panicking on `.lock().unwrap()`.
    pub fn state_unavailable() -> Self {
        Self::new(
            "state_unavailable",
            "应用状态暂时不可用，请重启 3D2Everything。",
        )
    }
}

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

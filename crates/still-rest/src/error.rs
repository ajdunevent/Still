use thiserror::Error;

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("couldn't reach Calm: {0}")]
    Unreachable(String),

    #[error("Calm rejected the session (HTTP {status})")]
    Unauthorized { status: u16 },

    #[error("Calm's bot protection blocked the request")]
    BotProtection,

    #[error("Calm returned HTTP {status}: {body}")]
    Unexpected { status: u16, body: String },

    #[error("response didn't match the expected shape: {0}")]
    Shape(String),
}

impl From<wreq::Error> for ApiError {
    fn from(err: wreq::Error) -> Self {
        ApiError::Unreachable(err.to_string())
    }
}

impl ApiError {
    pub(crate) fn from_status(status: u16, body: String) -> Self {
        let lower = body.to_ascii_lowercase();
        if ["blockscript", "pxappid", "\"appid\"", "px-captcha", "px-cdn", "perimeterx"]
            .iter()
            .any(|n| lower.contains(n))
        {
            return ApiError::BotProtection;
        }
        match status {
            401 | 403 => ApiError::Unauthorized { status },
            429 | 500..=599 => ApiError::Unreachable(format!("HTTP {status}")),
            _ => ApiError::Unexpected { status, body },
        }
    }

    pub fn needs_sign_in(&self) -> bool {
        matches!(self, ApiError::Unauthorized { .. })
    }
}

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("配置错误: {0}")]
    Config(String),

    #[error("解析错误: {0}")]
    Parse(String),

    #[error("加密错误: {0}")]
    Crypto(String),

    #[error("协议错误: {0}")]
    Protocol(String),

    #[error("鉴权失败: {0}")]
    Auth(String),

    #[error("无可用节点: {0}")]
    NoNode(String),

    #[error("上游连接失败: {0}")]
    Upstream(String),

    #[error("合规拦截: {0}")]
    Compliance(String),

    #[error("未找到: {0}")]
    NotFound(String),

    #[error("存储错误: {0}")]
    Store(String),

    #[error("超时")]
    Timeout,

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Error {
    pub fn protocol<S: Into<String>>(s: S) -> Self {
        Error::Protocol(s.into())
    }
    pub fn parse<S: Into<String>>(s: S) -> Self {
        Error::Parse(s.into())
    }
    pub fn upstream<S: Into<String>>(s: S) -> Self {
        Error::Upstream(s.into())
    }
}

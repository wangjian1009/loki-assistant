use loki_services_macros::loki_config;
use serde_json::json;

use super::{CLIENT, MODULE, TranslationService};
use crate::modules::config::model::{
    CheckerMetadata, ConfigDataType, ConfigItemMetadata, ConfigModuleMetadata,
};

#[loki_config]
fn metadata() -> ConfigModuleMetadata {
    ConfigModuleMetadata {
        id: MODULE.into(),
        name: "AI 翻译".into(),
        description: "通过 AI 统一代理中名为 translation 的客户端翻译文本。".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: [
            (
                "model",
                "翻译模型",
                "填写已绑定供应商支持的完整模型名。",
                "",
            ),
            (
                "protocol",
                "模型协议",
                "使用 responses、chat-completions 或 anthropic。",
                "responses",
            ),
        ]
        .into_iter()
        .map(|(key, name, description, default)| ConfigItemMetadata {
            key: key.into(),
            name: name.into(),
            description: description.into(),
            data_type: ConfigDataType::String,
            remote_access: Default::default(),
            required: false,
            default: Some(json!(default)),
            dictionary: None,
            list: None,
            file_path: None,
            executable: None,
            checker: (key == "protocol").then(|| CheckerMetadata {
                pattern: "^(responses|chat-completions|anthropic)$".into(),
                emacs_pattern: Some(r"\`\(responses\|chat-completions\|anthropic\)\'".into()),
                description: description.into(),
            }),
        })
        .collect(),
    }
}

pub(super) struct Settings {
    pub model: String,
    pub protocol: String,
    pub upstream: String,
    pub token: String,
}

impl TranslationService {
    pub(super) async fn settings(&self) -> Result<Settings, &'static str> {
        const MISSING_CLIENT: &str = "请在电脑端 AI 统一代理中创建名为 translation 的客户端。";
        const MISSING_MODEL: &str = "请在电脑端 AI 翻译设置中填写模型名。";
        let values = self
            .config
            .module_values(MODULE)
            .await
            .map_err(|_| MISSING_MODEL)?;
        let model = values["model"]
            .value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(MISSING_MODEL)?;
        let protocol = values["protocol"]
            .value
            .as_str()
            .ok_or("翻译协议配置无效。")?;
        let clients = self
            .config
            .value("llm", "clients")
            .await
            .map_err(|_| MISSING_CLIENT)?;
        let client = clients
            .value
            .as_array()
            .and_then(|all| all.iter().find(|client| client["name"] == CLIENT))
            .ok_or(MISSING_CLIENT)?;
        Ok(Settings {
            model: model.to_owned(),
            protocol: protocol.to_owned(),
            upstream: client["upstream"]
                .as_str()
                .ok_or(MISSING_CLIENT)?
                .to_owned(),
            token: client["token"]
                .as_str()
                .filter(|token| !token.is_empty())
                .ok_or(MISSING_CLIENT)?
                .to_owned(),
        })
    }
}

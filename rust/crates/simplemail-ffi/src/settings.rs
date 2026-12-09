use crate::{runtime::State, *};
use serde::{Deserialize, Serialize};
use simplemail_notify::{BarkAlgorithm, BarkSecrets, NotificationSettings, send_test_push};
use simplemail_translate::{
    DeepLConfig, LlmConfig, TranslateError, TranslationEngine, TranslationRequest,
    TranslationResult, TranslationRouter,
};

const GENERAL: &str = "general";
const TRANSLATION: &str = "translation";
const NOTIFICATIONS: &str = "notifications";
const DEEPL_KEY: &str = "translation:deepl:api_key";
const LLM_KEY: &str = "translation:llm:api_key";
const BARK_DEVICE: &str = "notification:bark:device_key";
const BARK_ENCRYPTION: &str = "notification:bark:encryption_key";

#[derive(Clone, uniffi::Record, Serialize, Deserialize)]
#[serde(default)]
pub struct FfiGeneralSettings {
    pub recall_delay_secs: u32,
    pub cache_limit_mb: u32,
    pub google_client_id: String,
    pub block_remote_images: bool,
}

impl Default for FfiGeneralSettings {
    fn default() -> Self {
        Self {
            recall_delay_secs: 10,
            cache_limit_mb: 512,
            google_client_id: String::new(),
            block_remote_images: true,
        }
    }
}

#[derive(Clone, uniffi::Record, Serialize, Deserialize)]
#[serde(default)]
pub struct FfiTranslationSettings {
    pub target_lang: String,
    pub engine: String,
    pub translate_subject: bool,
    pub deepl_base_url: String,
    pub llm_base_url: String,
    pub llm_model: String,
    pub custom_prompt: String,
    pub proxy_id: Option<String>,
}

impl Default for FfiTranslationSettings {
    fn default() -> Self {
        Self {
            target_lang: "zh-Hans".into(),
            engine: "apple".into(),
            translate_subject: true,
            deepl_base_url: String::new(),
            llm_base_url: "http://127.0.0.1:11434/v1".into(),
            llm_model: String::new(),
            custom_prompt: String::new(),
            proxy_id: None,
        }
    }
}

#[derive(Clone, uniffi::Record, Serialize, Deserialize)]
#[serde(default)]
pub struct FfiNotificationSettings {
    pub system_enabled: bool,
    pub enabled_accounts: Option<Vec<String>>,
    pub dnd_enabled: bool,
    pub dnd_start_minute: u16,
    pub dnd_end_minute: u16,
    pub bark_enabled: bool,
    pub bark_server_url: String,
    pub bark_algorithm: String,
    pub bark_include_snippet: bool,
    pub bark_proxy_id: Option<String>,
}

impl Default for FfiNotificationSettings {
    fn default() -> Self {
        Self {
            system_enabled: false,
            enabled_accounts: None,
            dnd_enabled: false,
            dnd_start_minute: 1320,
            dnd_end_minute: 480,
            bark_enabled: false,
            bark_server_url: String::new(),
            bark_algorithm: "aes256_cbc".into(),
            bark_include_snippet: false,
            bark_proxy_id: None,
        }
    }
}

#[derive(uniffi::Record)]
pub struct FfiTranslatedBlock {
    pub id: u32,
    pub html: String,
}

#[derive(uniffi::Enum)]
pub enum FfiTranslationOutcome {
    AlreadyTargetLanguage {
        detected_lang: String,
    },
    Translated {
        subject: Option<String>,
        blocks: Vec<FfiTranslatedBlock>,
        engine_label: String,
        target_lang: String,
        from_cache: bool,
    },
}

fn translate_error(error: TranslateError) -> MailError {
    match error {
        TranslateError::LanguagePackMissing {
            source_lang,
            target_lang,
        } => MailError::LanguagePackMissing {
            source_lang,
            target_lang,
        },
        TranslateError::UnknownSourceLanguage => failure("无法识别原文语言"),
        other => failure(other),
    }
}

enum Translator<'a> {
    Apple(&'a callbacks::Apple),
    DeepL(DeepLConfig),
    Llm(LlmConfig),
}

impl Translator<'_> {
    fn request<'a>(&'a self, s: &'a FfiTranslationSettings) -> TranslationRequest<'a> {
        TranslationRequest {
            target_lang: &s.target_lang,
            translate_subject: s.translate_subject,
            engine: match self {
                Self::Apple(a) => TranslationEngine::Apple(*a),
                Self::DeepL(d) => TranslationEngine::DeepL(d),
                Self::Llm(l) => TranslationEngine::Llm(l),
            },
        }
    }
}

impl State {
    pub fn general(&self) -> Result<FfiGeneralSettings, MailError> {
        Ok(self
            .store
            .setting(GENERAL)
            .map_err(failure)?
            .unwrap_or_default())
    }

    fn translator(
        &self,
        s: &FfiTranslationSettings,
        engine: &SimpleMailEngine,
    ) -> Result<Translator<'_>, MailError> {
        let key = |key: &str| {
            self.secrets
                .get_secret(key.into())
                .ok()
                .flatten()
                .filter(|s| !s.is_empty())
        };
        let route =
            |url: &str| engine.proxy(self.proxy_options(s.proxy_id.as_deref())?, url.into());
        match s.engine.as_str() {
            "apple" => Ok(Translator::Apple(&self.apple)),
            "deepl" => {
                let mut config = DeepLConfig {
                    api_key: key(DEEPL_KEY).unwrap_or_default(),
                    api_base_url: s.deepl_base_url.clone(),
                    proxy: Proxy::Direct,
                };
                config.proxy = route(config.base_url())?;
                Ok(Translator::DeepL(config))
            }
            "llm" => Ok(Translator::Llm(LlmConfig {
                base_url: s.llm_base_url.clone(),
                model: s.llm_model.clone(),
                api_key: key(LLM_KEY),
                custom_prompt: Some(s.custom_prompt.clone()).filter(|s| !s.is_empty()),
                prompt_version: "1".into(),
                proxy: route(&s.llm_base_url)?,
            })),
            _ => Err(failure("Unknown translation engine")),
        }
    }

    pub fn bark_secrets(&self, algorithm: BarkAlgorithm) -> Result<BarkSecrets, MailError> {
        Ok(BarkSecrets {
            device_key: self.secret(BARK_DEVICE)?,
            encryption_key: if algorithm == BarkAlgorithm::None {
                String::new()
            } else {
                self.secret(BARK_ENCRYPTION)?
            },
        })
    }

    pub fn notification_config(
        &self,
        engine: &SimpleMailEngine,
    ) -> Result<NotificationSettings, MailError> {
        let s = engine.get_notification_settings()?;
        let route = if s.bark_enabled {
            self.proxy_options(s.bark_proxy_id.as_deref())
                .and_then(|options| engine.proxy(options, s.bark_server_url.clone()))
        } else {
            Ok(Proxy::Direct)
        };
        Ok(NotificationSettings {
            system_enabled: s.system_enabled,
            enabled_accounts: s.enabled_accounts,
            dnd_enabled: s.dnd_enabled,
            dnd_start_minute: s.dnd_start_minute,
            dnd_end_minute: s.dnd_end_minute,
            bark_enabled: s.bark_enabled && route.is_ok(),
            bark_server_url: s.bark_server_url.clone(),
            bark_include_snippet: s.bark_include_snippet,
            bark_algorithm: algorithm(&s.bark_algorithm)?,
            bark_proxy: route.unwrap_or_default(),
            ..Default::default()
        })
    }
}

fn algorithm(value: &str) -> Result<BarkAlgorithm, MailError> {
    match value {
        "aes256_cbc" => Ok(BarkAlgorithm::Aes256Cbc),
        "aes128_cbc" => Ok(BarkAlgorithm::Aes128Cbc),
        "aes256_gcm" => Ok(BarkAlgorithm::Aes256Gcm),
        "aes128_gcm" => Ok(BarkAlgorithm::Aes128Gcm),
        "none" => Ok(BarkAlgorithm::None),
        _ => Err(failure("Select a Bark encryption algorithm")),
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub fn get_general_settings(&self) -> Result<FfiGeneralSettings, MailError> {
        self.state()?.general()
    }

    pub async fn save_general_settings(
        &self,
        mut settings: FfiGeneralSettings,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        if !(5..=30).contains(&settings.recall_delay_secs) || settings.cache_limit_mb == 0 {
            return Err(failure("Invalid recall delay or cache limit"));
        }
        settings.google_client_id = settings.google_client_id.trim().to_owned();
        if !settings.google_client_id.is_empty() {
            gmail::redirect_uri(&settings.google_client_id).map_err(|_| {
                failure("Google OAuth Client ID 格式错误，请填写 iOS 类型客户端的 ID。")
            })?;
        }
        state
            .store
            .set_setting(GENERAL, &settings)
            .map_err(failure)?;
        state.maintain_cache().await
    }

    pub fn get_translation_settings(&self) -> Result<FfiTranslationSettings, MailError> {
        Ok(self
            .state()?
            .store
            .setting(TRANSLATION)
            .map_err(failure)?
            .unwrap_or_default())
    }

    pub fn save_translation_settings(
        &self,
        settings: FfiTranslationSettings,
    ) -> Result<(), MailError> {
        if !matches!(settings.engine.as_str(), "apple" | "deepl" | "llm")
            || settings.target_lang.trim().is_empty()
        {
            return Err(failure("Select a target language and translation engine"));
        }
        self.state()?
            .store
            .set_setting(TRANSLATION, &settings)
            .map_err(failure)
    }

    pub fn clear_translation_cache(&self) -> Result<(), MailError> {
        TranslationRouter::clear_cache(&self.state()?.store).map_err(failure)
    }

    pub async fn test_translation(&self, sample_text: String) -> Result<String, MailError> {
        let s = self.get_translation_settings()?;
        let translator = self.state()?.translator(&s, self)?;
        TranslationRouter::test_translation(&translator.request(&s), &sample_text)
            .await
            .map_err(translate_error)
    }

    pub async fn translate_message(
        &self,
        account_id: String,
        message_id: i64,
    ) -> Result<FfiTranslationOutcome, MailError> {
        let state = self.state()?;
        let body = self.load_body(&account_id, message_id).await?.body;
        let s = self.get_translation_settings()?;
        let translator = state.translator(&s, self)?;
        let translated = TranslationRouter::translate_message(
            &state.store,
            message_id,
            &body,
            &body.subject,
            &translator.request(&s),
        )
        .await
        .map_err(translate_error)?;
        Ok(match translated {
            TranslationResult::AlreadyTargetLanguage { detected_lang } => {
                FfiTranslationOutcome::AlreadyTargetLanguage { detected_lang }
            }
            TranslationResult::Translated {
                subject,
                blocks,
                engine_label,
                from_cache,
            } => FfiTranslationOutcome::Translated {
                subject,
                blocks: blocks
                    .into_iter()
                    .map(|(id, html)| FfiTranslatedBlock { id, html })
                    .collect(),
                engine_label: engine_label.into(),
                target_lang: s.target_lang,
                from_cache,
            },
        })
    }

    pub fn get_notification_settings(&self) -> Result<FfiNotificationSettings, MailError> {
        Ok(self
            .state()?
            .store
            .setting(NOTIFICATIONS)
            .map_err(failure)?
            .unwrap_or_default())
    }

    pub fn save_notification_settings(
        &self,
        settings: FfiNotificationSettings,
    ) -> Result<(), MailError> {
        if settings.dnd_start_minute >= 1440 || settings.dnd_end_minute >= 1440 {
            return Err(failure("Invalid Do Not Disturb time"));
        }
        let mode = algorithm(&settings.bark_algorithm)?;
        let server = settings.bark_server_url.trim();
        if mode == BarkAlgorithm::None
            && !server.is_empty()
            && !server
                .split_once("://")
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        {
            return Err(failure("Bark 标准推送需要 HTTPS 服务器地址"));
        }
        self.state()?
            .store
            .set_setting(NOTIFICATIONS, &settings)
            .map_err(failure)
    }

    pub async fn send_test_bark_push(&self) -> Result<(), MailError> {
        let state = self.state()?;
        let settings = self.get_notification_settings()?;
        let mut config = state.notification_config(self)?;
        config.bark_proxy = self.proxy(
            state.proxy_options(settings.bark_proxy_id.as_deref())?,
            settings.bark_server_url,
        )?;
        send_test_push(&config, &state.bark_secrets(config.bark_algorithm)?)
            .await
            .map_err(failure)
    }
}

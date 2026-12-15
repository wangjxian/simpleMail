use crate::{runtime::State, *};
use serde::{Deserialize, Serialize};
use simplemail_notify::NotificationSettings;
use simplemail_translate::{
    DeepLConfig, LlmConfig, TranslateError, TranslationEngine, TranslationRequest,
    TranslationResult, TranslationRouter,
};

const GENERAL: &str = "general";
const TRANSLATION: &str = "translation";
const NOTIFICATIONS: &str = "notifications";
const PUSH: &str = "notification:push:v1";
const DEEPL_KEY: &str = "translation:deepl:api_key";
const LLM_KEY: &str = "translation:llm:api_key";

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
}

impl Default for FfiNotificationSettings {
    fn default() -> Self {
        Self {
            system_enabled: false,
            enabled_accounts: None,
            dnd_enabled: false,
            dnd_start_minute: 1320,
            dnd_end_minute: 480,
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

    pub fn notification_config(
        &self,
        engine: &SimpleMailEngine,
    ) -> Result<NotificationSettings, MailError> {
        let s = engine.get_notification_settings()?;
        let channel: Option<(String, bool, bool)> = self.store.setting(PUSH).map_err(failure)?;
        Ok(NotificationSettings {
            push: channel.map(|(account_id, receiving, forwarding)| {
                simplemail_notify::PushChannel {
                    account_id,
                    receiving,
                    relay: if forwarding && !receiving {
                        self.secret(PUSH)
                            .ok()
                            .and_then(|config| serde_json::from_str(&config).ok())
                    } else {
                        None
                    },
                }
            }),
            system_enabled: s.system_enabled,
            enabled_accounts: s.enabled_accounts,
            dnd_enabled: s.dnd_enabled,
            dnd_start_minute: s.dnd_start_minute,
            dnd_end_minute: s.dnd_end_minute,
            ..Default::default()
        })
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

    pub fn set_push_channel(
        &self,
        account_id: Option<String>,
        receiving: bool,
        forwarding: bool,
    ) -> Result<(), MailError> {
        let store = &self.state()?.store;
        if let Some(id) = account_id {
            if receiving && forwarding
                || store
                    .account(&id)
                    .map_err(failure)?
                    .is_none_or(|a| a.sync_paused)
            {
                return Err(failure("推送邮箱不可用"));
            }
            store
                .set_setting(PUSH, &(id, receiving, forwarding))
                .map_err(failure)
        } else {
            store.delete_setting(PUSH).map_err(failure)
        }
    }

    pub fn push_account_key(
        &self,
        account_id: String,
        namespace: String,
    ) -> Result<Option<String>, MailError> {
        Ok(self
            .state()?
            .store
            .account(&account_id)
            .map_err(failure)?
            .and_then(|a| a.push_key(&namespace)))
    }

    pub fn push_unread(&self, account_id: String) -> Result<i64, MailError> {
        self.state()?
            .store
            .push_unread(&account_id)
            .map_err(failure)
    }

    pub fn resolve_push(
        &self,
        account_id: String,
        namespace: String,
        owner: String,
        message: String,
        candidate: Option<i64>,
    ) -> Result<Option<i64>, MailError> {
        let store = &self.state()?.store;
        let Some(account) = store.account(&account_id).map_err(failure)? else {
            return Ok(None);
        };
        if account.push_key(&namespace).as_ref() != Some(&owner) {
            return Ok(None);
        }
        Ok(store
            .push_message(&account, &namespace, candidate, Some(&message))
            .map_err(failure)?
            .map(|(id, _)| id))
    }

    pub fn save_notification_settings(
        &self,
        settings: FfiNotificationSettings,
    ) -> Result<(), MailError> {
        if settings.dnd_start_minute >= 1440 || settings.dnd_end_minute >= 1440 {
            return Err(failure("Invalid Do Not Disturb time"));
        }
        self.state()?
            .store
            .set_setting(NOTIFICATIONS, &settings)
            .map_err(failure)
    }
}

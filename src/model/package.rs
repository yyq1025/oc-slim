//! The parts of the SDK that talk to a provider, by the names that the settings and the catalog use for them.

use opencode_ai as ai;
use opencode_ai::ProviderOptions;
use opencode_ai::providers as sdk;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::info::Fields;

const HOME: &str = "@opencode/ai/providers/";
const VERCEL: &str = "aisdk:";

pub struct Package {
    /// The rest of the name.
    pub path: &'static str,
    pub provider: &'static str,
    /// The kind of API it speaks.
    pub api: &'static str,
}

const fn package(path: &'static str, provider: &'static str, api: &'static str) -> Package {
    Package { path, provider, api }
}

const CHAT: &str = "chat-completions";
const RESPONSES: &str = "responses";
const MESSAGES: &str = "messages";

static PACKAGES: &[Package] = &[
    package("alibaba", "alibaba", CHAT),
    package("alibaba/chat", "alibaba", CHAT),
    package("alibaba/messages", "alibaba", MESSAGES),
    package("alibaba/responses", "alibaba", RESPONSES),
    package("amazon-bedrock", "amazon-bedrock", "converse"),
    package("amazon-bedrock/mantle", "amazon-bedrock", RESPONSES),
    package("amazon-bedrock/mantle/chat", "amazon-bedrock", CHAT),
    package("amazon-bedrock/mantle/messages", "amazon-bedrock", MESSAGES),
    package("amazon-bedrock/mantle/responses", "amazon-bedrock", RESPONSES),
    package("anthropic", "anthropic", MESSAGES),
    package("anthropic-compatible", "anthropic-compatible", MESSAGES),
    package("azure", "azure", RESPONSES),
    package("azure/chat", "azure", CHAT),
    package("azure/messages", "azure", MESSAGES),
    package("azure/responses", "azure", RESPONSES),
    package("baseten", "baseten", CHAT),
    package("cerebras", "cerebras", CHAT),
    package("cloudflare-ai-gateway", "cloudflare-ai-gateway", CHAT),
    package("cloudflare-workers-ai", "cloudflare-workers-ai", CHAT),
    package("cohere", "cohere", "cohere-chat"),
    package("cohere/chat", "cohere", CHAT),
    package("deepinfra", "deepinfra", CHAT),
    package("deepseek", "deepseek", CHAT),
    package("digitalocean", "digitalocean", CHAT),
    package("digitalocean/responses", "digitalocean", RESPONSES),
    package("fireworks", "fireworks", CHAT),
    package("google", "google", "generate-content"),
    package("google/interactions", "google", "interactions"),
    package("google-vertex", "google-vertex", "generate-content"),
    package("google-vertex/chat", "google-vertex", CHAT),
    package("google-vertex/gemini", "google-vertex", "generate-content"),
    package("google-vertex/interactions", "google-vertex", "interactions"),
    package("google-vertex/messages", "google-vertex", MESSAGES),
    package("google-vertex/mistral", "google-vertex", "mistral-chat"),
    package("google-vertex/responses", "google-vertex", RESPONSES),
    package("groq", "groq", CHAT),
    package("meta", "meta", RESPONSES),
    package("meta/chat", "meta", CHAT),
    package("meta/messages", "meta", MESSAGES),
    package("meta/responses", "meta", RESPONSES),
    package("minimax", "minimax", MESSAGES),
    package("minimax/chat", "minimax", CHAT),
    package("minimax/messages", "minimax", MESSAGES),
    package("minimax/responses", "minimax", RESPONSES),
    package("mistral", "mistral", "mistral-chat"),
    package("moonshot", "moonshotai", CHAT),
    package("moonshot/chat", "moonshotai", CHAT),
    package("moonshot/messages", "moonshotai", MESSAGES),
    package("moonshot/responses", "moonshotai", RESPONSES),
    package("openai", "openai", RESPONSES),
    package("openai/chat", "openai", CHAT),
    package("openai/responses", "openai", RESPONSES),
    package("openai-compatible", "openai-compatible", CHAT),
    package("openai-compatible/responses", "openai-compatible", RESPONSES),
    package("openrouter", "openrouter", CHAT),
    package("openrouter/responses", "openrouter", RESPONSES),
    package("togetherai", "togetherai", CHAT),
    package("venice", "venice", CHAT),
    package("venice/responses", "venice", RESPONSES),
    package("vercel-ai-gateway", "vercel-ai-gateway", MESSAGES),
    package("vercel-ai-gateway/chat", "vercel-ai-gateway", CHAT),
    package("vercel-ai-gateway/messages", "vercel-ai-gateway", MESSAGES),
    package("vercel-ai-gateway/responses", "vercel-ai-gateway", RESPONSES),
    package("xai", "xai", RESPONSES),
    package("zai", "zai", CHAT),
    package("zai/chat", "zai", CHAT),
    package("zai-coding-plan", "zai-coding-plan", CHAT),
    package("zai-coding-plan/chat", "zai-coding-plan", CHAT),
    package("zai-coding-plan/messages", "zai-coding-plan", MESSAGES),
    package("zai-coding-plan/responses", "zai-coding-plan", RESPONSES),
];

/// Which package stands in for one of the AI SDK of Vercel.
fn instead_of(npm: &str, provider: &str, model: Option<&str>) -> Option<String> {
    let host = match provider {
        "alibaba"
        | "alibaba-cn"
        | "alibaba-coding-plan"
        | "alibaba-coding-plan-cn"
        | "alibaba-token-plan"
        | "alibaba-token-plan-cn" => "alibaba",
        "kimi-for-coding" | "moonshotai" | "moonshotai-cn" => "moonshot",
        "minimax" | "minimax-cn" | "minimax-coding-plan" | "minimax-cn-coding-plan" => "minimax",
        "zai-coding-plan" | "zhipuai-coding-plan" => "zai-coding-plan",
        "meta" => "meta",
        _ => "",
    };
    let path = match (npm, provider) {
        ("@ai-sdk/openai-compatible", _) if !host.is_empty() => format!("{host}/chat"),
        ("@ai-sdk/anthropic", _) if !host.is_empty() => format!("{host}/messages"),
        ("@ai-sdk/openai", _) if !host.is_empty() => format!("{host}/responses"),
        ("@ai-sdk/openai-compatible", "zai" | "zhipuai") => "zai/chat".to_owned(),
        ("@ai-sdk/openai-compatible", "cohere") => "cohere/chat".to_owned(),
        ("@ai-sdk/openai-compatible", "fireworks-ai") => "fireworks".to_owned(),
        ("@ai-sdk/openai-compatible", "google-vertex") => "google-vertex/chat".to_owned(),
        ("@ai-sdk/mistral", "google-vertex") => "google-vertex/mistral".to_owned(),
        (
            "@ai-sdk/openai-compatible",
            "baseten" | "cloudflare-ai-gateway" | "cloudflare-workers-ai" | "deepseek" | "digitalocean",
        )
        | ("@ai-sdk/anthropic" | "@ai-sdk/openai", "cloudflare-ai-gateway") => provider.to_owned(),
        ("@ai-sdk/amazon-bedrock/mantle", _) => match model.unwrap_or_default() {
            "" => "amazon-bedrock/mantle",
            id if id.contains("anthropic.") => "amazon-bedrock/mantle/messages",
            id if id.contains("gpt-oss") => "amazon-bedrock/mantle/chat",
            _ => "amazon-bedrock/mantle/responses",
        }
        .to_owned(),
        ("@ai-sdk/alibaba", _) => "alibaba/chat".to_owned(),
        ("@ai-sdk/azure", _) => "azure/responses".to_owned(),
        ("@ai-sdk/google-vertex/anthropic", _) => "google-vertex/messages".to_owned(),
        ("@ai-sdk/gateway", _) => "vercel-ai-gateway".to_owned(),
        ("@openrouter/ai-sdk-provider", _) => "openrouter".to_owned(),
        ("ai-gateway-provider", _) => "cloudflare-ai-gateway".to_owned(),
        ("venice-ai-sdk-provider", _) => "venice".to_owned(),
        _ => npm.strip_prefix("@ai-sdk/")?.to_owned(),
    };
    PACKAGES.iter().any(|package| package.path == path).then(|| format!("{HOME}{path}"))
}

/// The name this server uses for a package. A name it does not know stays as it is.
pub fn name(given: &str, provider: &str, model: Option<&str>) -> String {
    let npm = given.strip_prefix(VERCEL).unwrap_or(given);
    let npm = npm.replacen("@opencode-ai/ai/", "@opencode/ai/", 1);
    match npm.starts_with(HOME) {
        true => npm,
        false => instead_of(&npm, provider, model).unwrap_or_else(|| given.to_owned()),
    }
}

impl Package {
    pub fn find(name: &str) -> Option<&'static Self> {
        let path = name.strip_prefix(HOME)?;
        PACKAGES.iter().find(|package| package.path == path)
    }

    /// The part of the SDK for this package, set up with `settings`.
    pub fn open(&self, id: &str, settings: &Fields) -> Result<ai::Provider, String> {
        let text = |key: &str| settings.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
        let base = text("baseURL");
        let wrong = |error: ai::AiError| error.to_string();
        let provider = match self.provider {
            "alibaba" => {
                let config = sdk::alibaba::AlibabaConfig::region(text("region").unwrap_or("singapore"));
                let config = match base {
                    Some(base) => config.with_base_url(base),
                    None => config,
                };
                sdk::alibaba::Alibaba::from_config(config).map_err(wrong)?.into_provider()
            }
            "amazon-bedrock" => {
                let mut builder = sdk::amazon_bedrock::AmazonBedrock::builder();
                if let Some(region) = text("region") {
                    builder = builder.region(region);
                }
                if let Some(profile) = text("profile") {
                    builder = builder.profile(profile).auth_mode(sdk::amazon_bedrock::AwsAuthMode::SigV4);
                }
                builder.build().map_err(wrong)?.into_provider()
            }
            "anthropic" => sdk::anthropic::Anthropic::from_env().into_provider(),
            "anthropic-compatible" => {
                sdk::anthropic_compatible::AnthropicCompatible::with_id(id, base.unwrap_or_default()).into_provider()
            }
            "azure" => {
                let mut builder = sdk::azure::Azure::builder();
                if let Some(resource) = text("resourceName") {
                    builder = builder.resource_name(resource);
                }
                if let Some(base) = base {
                    builder = builder.base_url(base);
                }
                if let Some(version) = text("apiVersion") {
                    builder = builder.api_version(version);
                }
                let by_deployment = settings.get("useDeploymentBasedUrls") == Some(&Value::Bool(true));
                let azure = builder.use_deployment_based_urls(by_deployment).build().map_err(wrong)?;
                return Ok(azure.into_provider());
            }
            "baseten" => sdk::baseten::Baseten::from_env().into_provider(),
            "cerebras" => sdk::cerebras::Cerebras::from_env().into_provider(),
            "cloudflare-ai-gateway" => {
                let config = sdk::cloudflare_ai_gateway::CloudflareAiGatewayConfig {
                    account_id: text("accountId").map(str::to_owned),
                    gateway_id: text("gatewayId").map(str::to_owned),
                    ..Default::default()
                };
                sdk::cloudflare_ai_gateway::CloudflareAiGateway::from_config(config).into_provider()
            }
            "cloudflare-workers-ai" => {
                let config = sdk::cloudflare_workers_ai::CloudflareWorkersAiConfig {
                    account_id: text("accountId").map(str::to_owned),
                    ..Default::default()
                };
                sdk::cloudflare_workers_ai::CloudflareWorkersAi::from_config(config).into_provider()
            }
            "cohere" => sdk::cohere::Cohere::from_env().into_provider(),
            "deepinfra" => sdk::deepinfra::DeepInfra::from_env().into_provider(),
            "deepseek" => sdk::deepseek::DeepSeek::from_env().into_provider(),
            "digitalocean" => sdk::digitalocean::DigitalOcean::from_env().into_provider(),
            "fireworks" => sdk::fireworks::Fireworks::from_env().into_provider(),
            "google" => sdk::google::Google::from_env().into_provider(),
            "google-vertex" => {
                let mut builder = sdk::google_vertex::GoogleVertex::builder();
                if let Some(project) = text("project") {
                    builder = builder.project(project);
                }
                if let Some(location) = text("location") {
                    builder = builder.location(location);
                }
                builder.build().into_provider()
            }
            "groq" => sdk::groq::Groq::from_env().into_provider(),
            "meta" => sdk::meta::Meta::from_env().into_provider(),
            "minimax" => sdk::minimax::MiniMax::from_env().into_provider(),
            "mistral" => sdk::mistral::Mistral::from_env().into_provider(),
            "moonshotai" => sdk::moonshot::Moonshot::from_env().into_provider(),
            "openai" => sdk::openai::OpenAi::from_env().into_provider(),
            "openai-compatible" => {
                sdk::openai_compatible::OpenAiCompatible::with_id(id, base.unwrap_or_default()).into_provider()
            }
            "openrouter" => sdk::openrouter::OpenRouter::from_env().into_provider(),
            "togetherai" => sdk::togetherai::TogetherAi::from_env().into_provider(),
            "venice" => sdk::venice::Venice::from_env().into_provider(),
            "vercel-ai-gateway" => sdk::vercel_ai_gateway::VercelAiGateway::from_env().into_provider(),
            "xai" => sdk::xai::Xai::from_env().into_provider(),
            "zai" => sdk::zai::Zai::from_env().into_provider(),
            "zai-coding-plan" => sdk::zai_coding_plan::ZaiCodingPlan::from_env().into_provider(),
            other => return Err(format!("{other} is not supported")),
        };
        Ok(match base {
            Some(base) => provider.base_url(base),
            None => provider,
        })
    }

    /// Turns settings into options of a request. What the SDK has no option for goes into the body as it is.
    pub fn options(&self, settings: Fields) -> (Option<ProviderOptions>, Fields) {
        match (self.provider, self.api) {
            (_, MESSAGES) => fit::<sdk::anthropic::AnthropicOptions>(snake(settings)),
            ("alibaba", CHAT) => fit::<ai::schema::provider_options::AlibabaChatOptions>(settings),
            ("groq", _) => fit::<sdk::groq::GroqOptions>(settings),
            ("minimax", CHAT) => fit::<ai::schema::provider_options::MiniMaxChatOptions>(settings),
            ("moonshotai", CHAT) => fit::<ai::schema::provider_options::MoonshotChatOptions>(settings),
            ("openrouter", _) => fit::<ai::schema::provider_options::OpenRouterOptions>(settings),
            ("venice", CHAT) => fit::<ai::schema::provider_options::VeniceOptions>(settings),
            ("zai" | "zai-coding-plan", CHAT) => fit::<ai::schema::provider_options::ZaiChatOptions>(settings),
            (_, "generate-content") => fit::<sdk::google::GeminiOptions>(settings),
            (_, "interactions") => fit::<sdk::google::GoogleInteractionsOptions>(settings),
            (_, "converse") => fit::<sdk::amazon_bedrock::BedrockConverseOptions>(settings),
            (_, "cohere-chat") => fit::<ai::schema::provider_options::CohereOptions>(settings),
            (_, "mistral-chat") => fit::<ai::schema::provider_options::MistralOptions>(settings),
            (_, RESPONSES) => fit::<sdk::openai::OpenAiResponsesOptions>(settings),
            _ => fit::<ai::schema::provider_options::OpenAiChatOptions>(settings),
        }
    }
}

/// Puts every field into `T` that belongs there, and gives back the rest.
fn fit<T: DeserializeOwned + Default + PartialEq + Into<ProviderOptions>>(
    settings: Fields,
) -> (Option<ProviderOptions>, Fields) {
    let read = |fields: Fields| serde_json::from_value::<T>(Value::Object(fields)).ok();
    // A field that does not belong to `T` changes nothing.
    let belongs = |key: &str, value: &Value| {
        read(Map::from_iter([(key.to_owned(), value.clone())])).is_some_and(|options| options != T::default())
    };
    let (known, rest): (Fields, Fields) = settings.into_iter().partition(|(key, value)| belongs(key, value));
    (read(known).filter(|options| *options != T::default()).map(Into::into), rest)
}

/// `budgetTokens` becomes `budget_tokens`.
fn snake(fields: Fields) -> Fields {
    let name = |key: &str| {
        let mut name = String::with_capacity(key.len() + 4);
        for letter in key.chars() {
            if letter.is_ascii_uppercase() {
                name.push('_');
            }
            name.push(letter.to_ascii_lowercase());
        }
        name
    };
    let change = |(key, value): (String, Value)| {
        let value = match value {
            Value::Object(inner) => Value::Object(snake(inner)),
            value => value,
        };
        (if key == "contextManagement" { key } else { name(&key) }, value)
    };
    fields.into_iter().map(change).collect()
}

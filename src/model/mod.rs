//! The models the settings name, and how to reach them.

pub mod failure;

use std::fmt;

use indexmap::IndexMap;
use opencode_ai as ai;
use opencode_ai::providers::{
    anthropic::Anthropic, google::Google, openai::OpenAi, openai_compatible::OpenAiCompatible,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::config::Entry;
use crate::run::Estimate;
use crate::session::{Model, Tokens};

/// Used when a model does not say how much it can write, and the most that is ever asked for.
const DEFAULT_OUTPUT: u64 = 32_000;
const MAX_OUTPUT: u64 = 256_000;
/// This much is asked for even when there seems to be no room.
const MIN_OUTPUT: u64 = 1024;

/// A company or a server that runs models.
#[derive(Debug, Clone, Deserialize)]
struct Provider {
    name: Option<String>,
    package: Option<String>,
    #[serde(default)]
    settings: Map<String, Value>,
    #[serde(flatten)]
    extra: Extra,
    #[serde(default)]
    models: IndexMap<String, Value>,
}

/// What is added to requests.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Extra {
    headers: IndexMap<String, String>,
    body: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Entrance {
    #[serde(rename = "modelID")]
    id: Option<String>,
    name: Option<String>,
    package: Option<String>,
    settings: Map<String, Value>,
    #[serde(flatten)]
    extra: Extra,
    limit: Limit,
    cost: Costs,
    variants: Option<Vec<Variant>>,
    disabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Variant {
    id: String,
    settings: Map<String, Value>,
    #[serde(flatten)]
    extra: Extra,
}

/// In tokens.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct Limit {
    context: u64,
    input: u64,
    output: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Costs {
    One(Cost),
    Many(Vec<Cost>),
}

impl Default for Costs {
    fn default() -> Self {
        Self::Many(vec![])
    }
}

/// Dollars for a million tokens.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Cost {
    input: f64,
    output: f64,
    cache: CacheCost,
    /// Only for requests with more tokens than this.
    tier: Option<Tier>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct CacheCost {
    read: f64,
    write: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct Tier {
    size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Package {
    OpenAi,
    OpenAiCompatible,
    Anthropic,
    Google,
}

impl Package {
    /// The settings may use the names of the packages for the AI SDK of Vercel.
    fn named(name: &str) -> Option<Self> {
        match name.rsplit('/').next()? {
            "openai" => Some(Self::OpenAi),
            "openai-compatible" => Some(Self::OpenAiCompatible),
            "anthropic" => Some(Self::Anthropic),
            "google" => Some(Self::Google),
            _ => None,
        }
    }

    fn address(self) -> &'static str {
        match self {
            Self::OpenAi => "@opencode/ai/providers/openai",
            Self::OpenAiCompatible => "@opencode/ai/providers/openai-compatible",
            Self::Anthropic => "@opencode/ai/providers/anthropic",
            Self::Google => "@opencode/ai/providers/google",
        }
    }
}

/// Everything the settings say about models.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    providers: IndexMap<String, Provider>,
    default: Option<Model>,
}

/// A model that is ready to be asked.
#[derive(Debug, Clone)]
pub struct Chosen {
    pub reference: Model,
    pub name: String,
    pub handle: ai::Model,
    pub effort: Option<String>,
    pub http: ai::HttpOptions,
    limit: Limit,
    costs: Vec<Cost>,
}

/// Why there is no model to ask.
#[derive(Debug, Clone, PartialEq)]
pub enum Missing {
    /// Nothing is configured at all.
    None,
    Model(Model),
    Variant(Model),
    Package {
        provider: String,
        package: String,
    },
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "No model is available. Add a provider with a model to the settings."),
            Self::Model(model) => write!(f, "Model unavailable: {}/{}", model.provider, model.id),
            Self::Variant(model) => {
                let variant = model.variant.as_deref().unwrap_or_default();
                write!(f, "Variant unavailable for {}/{}: {variant}", model.provider, model.id)
            }
            Self::Package { provider, package } => write!(f, "Provider {provider} needs {package}, which is unknown"),
        }
    }
}

impl Catalog {
    pub fn new(entries: &[Entry]) -> Self {
        let mut raw = Map::new();
        let mut default = None;
        for entry in entries {
            let Entry::Document { info, .. } = entry else { continue };
            if let Some(Value::Object(providers)) = &info.providers {
                merge(&mut raw, providers);
            }
            if let Some(choice) = &info.model {
                let (id, provider) = (choice.model.clone(), choice.provider.clone());
                default = Some(Model { id, provider, variant: choice.variant.clone() });
            }
        }
        let read = |(id, value): (String, Value)| match serde_json::from_value(value) {
            Ok(provider) => Some((id, provider)),
            Err(error) => {
                tracing::warn!(provider = id, %error, "the settings of a provider do not fit");
                None
            }
        };
        Self { providers: raw.into_iter().filter_map(read).collect(), default }
    }

    /// The model `wanted`, or the usual one.
    pub fn choose(&self, wanted: Option<&Model>) -> Result<Chosen, Missing> {
        match wanted.or(self.default.as_ref()) {
            Some(model) => self.find(model),
            None => {
                let first = self.providers.iter().find_map(|(provider, info)| {
                    let id = info.models.keys().find(|id| self.model(provider, id).is_some())?;
                    Some(Model { id: id.clone(), provider: provider.clone(), variant: None })
                });
                self.find(&first.ok_or(Missing::None)?)
            }
        }
    }

    /// Reads `provider/model` or `provider/model#variant`, as a model writes it.
    pub fn named(&self, text: &str) -> Result<Model, String> {
        let wrong =
            || format!("Invalid model \"{text}\". Use \"providerID/modelID\" or \"providerID/modelID#variant\".");
        let (path, variant) = text.split_once('#').map_or((text, None), |(path, variant)| (path, Some(variant)));
        let (provider, id) = path.split_once('/').ok_or_else(wrong)?;
        if provider.is_empty() || id.is_empty() || variant == Some("") {
            return Err(wrong());
        }
        let Some(found) = self.model(provider, id) else {
            return Err(format!("Model \"{path}\" is not available. Use the models tool to see what is available."));
        };
        let known: Vec<_> = variants(&found).into_iter().map(|variant| variant.id).collect();
        match variant {
            Some(_) if known.is_empty() => {
                return Err(format!("Model \"{path}\" has no variants. Omit the variant."));
            }
            Some(variant) if !known.iter().any(|id| id == variant) => {
                let known = known.join(", ");
                return Err(format!("Variant \"{variant}\" is not available for \"{path}\". Available: {known}."));
            }
            _ => {}
        }
        Ok(Model { id: id.to_owned(), provider: provider.to_owned(), variant: variant.map(str::to_owned) })
    }

    fn model(&self, provider: &str, id: &str) -> Option<Entrance> {
        let raw = self.providers.get(provider)?.models.get(id)?;
        serde_json::from_value::<Entrance>(raw.clone()).ok().filter(|model| !model.disabled)
    }

    /// The same model thinking as little as it can.
    pub fn quick(&self, model: &Model) -> Model {
        let ids: Vec<_> = self.model(&model.provider, &model.id).map(|found| variants(&found)).unwrap_or_default();
        let least = ["none", "minimal", "low"].into_iter().find(|id| ids.iter().any(|variant| variant.id == *id));
        Model { variant: least.map(str::to_owned), ..model.clone() }
    }

    fn find(&self, wanted: &Model) -> Result<Chosen, Missing> {
        let missing = || Missing::Model(wanted.clone());
        let provider = self.providers.get(&wanted.provider).ok_or_else(missing)?;
        let model = self.model(&wanted.provider, &wanted.id).ok_or_else(missing)?;
        let variant = match wanted.variant.as_deref() {
            None | Some("default") => Variant::default(),
            Some(id) => variants(&model)
                .into_iter()
                .find(|variant| variant.id == id)
                .ok_or_else(|| Missing::Variant(wanted.clone()))?,
        };
        let mut settings = provider.settings.clone();
        merge(&mut settings, &model.settings);
        merge(&mut settings, &variant.settings);
        let package = model.package.as_ref().or(provider.package.as_ref()).map_or("openai-compatible", String::as_str);
        let known = Package::named(package)
            .ok_or_else(|| Missing::Package { provider: wanted.provider.clone(), package: package.to_owned() })?;
        let text = |key: &str| settings.get(key).and_then(Value::as_str);

        let base = text("baseURL");
        let mut handle = match known {
            Package::OpenAi => OpenAi::from_env().into_provider(),
            Package::Anthropic => Anthropic::from_env().into_provider(),
            Package::Google => Google::from_env().into_provider(),
            Package::OpenAiCompatible => {
                OpenAiCompatible::with_id(wanted.provider.as_str(), base.unwrap_or_default()).into_provider()
            }
        };
        if let Some(base) = base {
            handle = handle.base_url(base);
        }
        if let Some(key) = text("apiKey") {
            handle = handle.api_key(key);
        }
        let mut http = ai::HttpOptions::default();
        let mut body = Map::new();
        for extra in [&provider.extra, &model.extra, &variant.extra] {
            http = extra.headers.iter().fold(http, |http, (name, value)| http.header(name, value));
            merge(&mut body, &extra.body);
        }
        if !body.is_empty() {
            http = http.body(Value::Object(body));
        }
        let id = model.id.as_deref().unwrap_or(&wanted.id);
        Ok(Chosen {
            handle: handle.try_model(id).map_err(|_| missing())?,
            effort: text("reasoningEffort").map(str::to_owned),
            http,
            reference: wanted.clone().full(),
            name: model.name.clone().unwrap_or_else(|| wanted.id.clone()),
            limit: model.limit,
            costs: match model.cost {
                Costs::One(cost) => vec![cost],
                Costs::Many(costs) => costs,
            },
        })
    }

    /// The providers the way clients see them.
    pub fn providers(&self) -> Vec<Value> {
        self.providers.iter().map(|(id, provider)| provider.shown(id)).collect()
    }
}

impl Provider {
    fn shown(&self, id: &str) -> Value {
        let package = self.package.as_deref().unwrap_or("openai-compatible");
        let mut settings = self.settings.clone();
        settings.insert("provider".to_owned(), id.into());
        json!({
            "id": id,
            "name": self.name.as_deref().unwrap_or(id),
            "activation": "enabled",
            "package": Package::named(package).map_or_else(|| package.to_owned(), |known| known.address().to_owned()),
            "settings": settings,
        })
    }
}

impl Chosen {
    /// How much the model can write at most.
    pub fn most_output(&self) -> u64 {
        if self.limit.output == 0 { DEFAULT_OUTPUT } else { self.limit.output }.min(MAX_OUTPUT)
    }

    /// How much the model may write after a request of this size. `margin` percent of what it can read are left alone.
    pub fn room(&self, size: Estimate, margin: u64) -> u64 {
        let most = self.most_output();
        if self.limit.context == 0 {
            return most;
        }
        let used = size.counted + (size.guessed * 115).div_ceil(100);
        let left = (self.limit.context * (100 - margin) / 100).saturating_sub(used);
        most.min(left.max(MIN_OUTPUT))
    }

    /// How much the model can read, if anybody knows. What it can read altogether includes its answer.
    pub fn window(&self) -> Option<u64> {
        let Limit { context, input, .. } = self.limit;
        match (context, input) {
            (0, 0) => None,
            (0, limit) | (limit, 0) => Some(limit),
            (context, input) => Some(context.min(input)),
        }
    }

    /// The tokens of a request and what they cost.
    pub fn bill(&self, usage: Option<&ai::Usage>) -> (Tokens, f64) {
        let Some(usage) = usage else { return Default::default() };
        let count = |tokens: Option<u64>| tokens.unwrap_or(0) as i64;
        let (read, write) = (count(usage.cache_read_input_tokens), count(usage.cache_write_input_tokens));
        let reasoning = count(usage.reasoning_tokens);
        let input = usage.non_cached_input_tokens.map_or(count(usage.input_tokens) - read - write, |new| new as i64);
        let tokens = Tokens {
            input: input.max(0),
            output: (count(usage.output_tokens) - reasoning).max(0),
            reasoning,
            cache: crate::session::Cache { read, write },
        };
        let cost = match &usage.cost {
            Some(cost) if cost.source == ai::UsageCostSource::Provider => cost.usd,
            _ => self.price(&tokens),
        };
        (tokens, cost)
    }

    fn price(&self, tokens: &Tokens) -> f64 {
        let context = tokens.input + tokens.cache.read + tokens.cache.write;
        let size = |cost: &&Cost| cost.tier.as_ref().map_or(-1, |tier| tier.size);
        let Some(cost) = self.costs.iter().filter(|cost| context > size(cost)).max_by_key(size) else { return 0.0 };
        let sum = tokens.input as f64 * cost.input
            + (tokens.output + tokens.reasoning) as f64 * cost.output
            + tokens.cache.read as f64 * cost.cache.read
            + tokens.cache.write as f64 * cost.cache.write;
        sum / 1_000_000.0
    }
}

/// The ways to use the model. Without settings of its own a model can think a little, a fair amount or a lot.
fn variants(model: &Entrance) -> Vec<Variant> {
    model.variants.clone().unwrap_or_else(|| {
        let effort = |id: &str| Variant {
            id: id.to_owned(),
            settings: Map::from_iter([("reasoningEffort".to_owned(), id.into())]),
            extra: Extra::default(),
        };
        ["low", "medium", "high"].map(effort).to_vec()
    })
}

/// Writes `new` over `old`, field by field.
fn merge(old: &mut Map<String, Value>, new: &Map<String, Value>) {
    for (key, value) in new {
        match (old.get_mut(key), value) {
            (Some(Value::Object(old)), Value::Object(new)) => merge(old, new),
            _ => drop(old.insert(key.clone(), value.clone())),
        }
    }
}

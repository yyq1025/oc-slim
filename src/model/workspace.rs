//! What a key of OpenCode opens besides the models that are paid by use. It belongs to a workspace, which may have a
//! subscription such as OpenCode Go, and may have switched off some models. Only OpenCode can tell.

use std::env;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use super::catalog::Wanted;
use crate::account::Connection;
use crate::account::store::{Secret, Store};
use crate::config::settings::ModelChoice;
use crate::session::Model;

pub const OPENCODE: &str = "opencode";
const VARIABLE: &str = "OPENCODE_API_KEY";
const CONSOLE: &str = "https://opencode.ai/console";
const PATIENCE: Duration = Duration::from_secs(5);
/// How long an answer counts, and how soon to ask again if there was none.
const FRESH: Duration = Duration::from_secs(5 * 60);
const AGAIN: Duration = Duration::from_secs(30);

/// The answer for one account.
#[derive(Default)]
pub struct Offer {
    pub connection: Option<Connection>,
    answer: Option<Value>,
    pub providers: Vec<(String, Wanted)>,
    pub default: Option<Model>,
}

impl Offer {
    fn new(connection: Option<Connection>, answer: Option<Value>) -> Self {
        let mut offer = Self { connection, answer, ..Self::default() };
        let Some(answer) = &offer.answer else { return offer };
        if answer["policies"].as_array().is_some_and(|policies| !policies.is_empty()) {
            tracing::warn!("this OpenCode workspace has policies, which oc-slim cannot keep. Its models are left out");
            return offer;
        }
        for (id, value) in answer["providers"].as_object().into_iter().flatten() {
            match Wanted::deserialize(without_secrets(value)) {
                Ok(wanted) => offer.providers.push((id.clone(), wanted)),
                Err(error) => tracing::warn!(provider = id, %error, "what OpenCode says about a provider does not fit"),
            }
        }
        let choice = ModelChoice::deserialize(&answer["model"]).ok();
        // It has no say in providers of the user's own.
        let choice = choice.filter(|choice| offer.has(&choice.provider));
        offer.default = choice.map(|ModelChoice { provider, model, variant }| Model { id: model, provider, variant });
        offer
    }

    pub fn has(&self, provider: &str) -> bool {
        self.providers.iter().any(|(id, _)| id == provider)
    }
}

/// The account is what logs in, and nothing that comes from outside.
fn without_secrets(provider: &Value) -> Value {
    let mut provider = provider.clone();
    let clean = |of: &mut Value| {
        if let Some(settings) = of.get_mut("settings").and_then(Value::as_object_mut) {
            settings.retain(|name, _| !["apiKey", "authToken", "accessToken"].contains(&name.as_str()));
        }
    };
    clean(&mut provider);
    let models = provider.get_mut("models").and_then(Value::as_object_mut);
    for (_, model) in models.into_iter().flatten() {
        clean(model);
        model.get_mut("variants").and_then(Value::as_array_mut).into_iter().flatten().for_each(clean);
    }
    provider
}

pub struct Workspace {
    accounts: Arc<Store>,
    client: reqwest::Client,
    known: RwLock<Arc<Offer>>,
    asking: Mutex<()>,
}

impl Workspace {
    pub fn new(accounts: Arc<Store>, client: reqwest::Client) -> Self {
        Self { accounts, client, known: RwLock::default(), asking: Mutex::default() }
    }

    /// The account in use.
    fn connection(&self) -> Option<Connection> {
        let accounts = self.accounts.all();
        let account = accounts.iter().find(|account| account.integration == OPENCODE).cloned();
        let is_set = || env::var_os(VARIABLE).is_some_and(|key| !key.is_empty());
        account.map(Connection::Account).or_else(|| is_set().then(|| Connection::Env(VARIABLE.to_owned())))
    }

    fn known(&self) -> Arc<Offer> {
        self.known.read().unwrap().clone()
    }

    /// What there is for the account in use. Waits for OpenCode only after the account has changed.
    pub async fn offer(&self) -> Arc<Offer> {
        if self.known().connection == self.connection() {
            return self.known();
        }
        let _one = self.asking.lock().await;
        let connection = self.connection();
        if self.known().connection != connection {
            let answer = self.ask(connection.as_ref()).await;
            let answer = answer.inspect_err(|error| tracing::warn!(%error, "OpenCode does not say what the key opens"));
            *self.known.write().unwrap() = Arc::new(Offer::new(connection, answer.ok()));
        }
        self.known()
    }

    /// Asks again after a while, and tells whether something is different. Without an answer the last one still counts.
    pub async fn renew(&self) -> bool {
        let known = self.known();
        tokio::time::sleep(if known.answer.is_some() { FRESH } else { AGAIN }).await;
        let _one = self.asking.lock().await;
        let connection = self.connection();
        if connection.is_none() || self.known().connection != connection {
            return false;
        }
        match self.ask(connection.as_ref()).await {
            Ok(answer) if self.known().answer.as_ref() != Some(&answer) => {
                *self.known.write().unwrap() = Arc::new(Offer::new(connection, Some(answer)));
                true
            }
            _ => false,
        }
    }

    async fn ask(&self, connection: Option<&Connection>) -> reqwest::Result<Value> {
        let Some(secret) = connection.and_then(Connection::secret) else { return Ok(Value::Null) };
        let token = match &secret {
            Secret::Key { key, .. } => key,
            Secret::OAuth { access, .. } => access,
            Secret::External { .. } => return Ok(Value::Null),
        };
        let console = secret.answer("server").unwrap_or(CONSOLE);
        // Accounts from before August 2026 name an address that is not used any more.
        let console = console.replacen("https://console.opencode.ai", CONSOLE, 1);
        let mut request = self.client.get(format!("{console}/api/v2/config")).bearer_auth(token).timeout(PATIENCE);
        if let Some(organization) = secret.answer("orgID") {
            request = request.header("x-org-id", organization);
        }
        let answer = request.send().await?;
        // There is no such workspace.
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(Value::Null);
        }
        answer.error_for_status()?.json().await
    }
}

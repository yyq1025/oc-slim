//! The ways to connect an account.

use std::collections::BTreeSet;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_with::skip_serializing_none;

use crate::form::{Choice, Field, Kind};
use crate::model::info::Fields;

#[skip_serializing_none]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Method {
    Key {
        label: Option<String>,
        form: Option<Vec<Field>>,
    },
    /// A variable of the server holds the key.
    Env {
        names: Vec<String>,
    },
    /// The login is kept by another program.
    External {
        id: &'static str,
        label: &'static str,
        form: Vec<Field>,
    },
    OAuth {
        id: String,
        label: String,
    },
}

pub const AWS_PROFILE: &str = "aws-profile";
pub const GOOGLE: &str = "google-adc";

fn key(label: &str, form: Vec<Field>) -> Method {
    Method::Key { label: Some(label.to_owned()), form: Some(form).filter(|form| !form.is_empty()) }
}

fn names(names: &[&str]) -> Method {
    Method::Env { names: names.iter().map(|name| (*name).to_owned()).collect() }
}

fn ask(key: &str, title: &str, placeholder: &str) -> Field {
    Field {
        title: Some(title.to_owned()),
        placeholder: Some(placeholder.to_owned()),
        required: Some(true),
        ..Field::new(key.to_owned(), Kind::String)
    }
}

/// A question with suggestions.
fn pick(field: Field, description: String, known: Vec<String>) -> Field {
    let choice = |value: String| Choice { label: value.clone(), value, description: None };
    Field {
        description: Some(description),
        min_length: Some(1),
        pattern: Some("\\S".to_owned()),
        custom: Some(true),
        options: Some(known.into_iter().map(choice).collect()),
        ..field
    }
}

/// The first of the variables that is set.
pub fn variable(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| env::var(name).ok()).filter(|value| !value.is_empty())
}

/// How an account of `provider` is connected. `variables` may hold its key, `settings` are those of the user.
pub fn of(provider: &str, variables: &[String], settings: &Fields, home: &Path) -> Vec<Method> {
    let has = |key: &str| settings.get(key).is_some_and(|value| value.is_string());
    let usual = || Method::Env { names: variables.to_vec() };
    match provider {
        "amazon-bedrock" => vec![
            key("Bedrock API key", vec![]),
            names(&["AWS_BEARER_TOKEN_BEDROCK"]),
            Method::External {
                id: AWS_PROFILE,
                label: "AWS profile (SSO or named profile)",
                form: vec![profile(home)],
            },
        ],
        "azure" => {
            let known = has("baseURL") || has("resourceName") || variable(&AZURE_RESOURCE).is_some();
            let form = [ask("resourceName", "Enter Azure Resource Name", "e.g. my-models")];
            let form = form.into_iter().filter(|_| !known).collect();
            vec![key("API key", form), names(&["AZURE_API_KEY", "AZURE_COGNITIVE_SERVICES_API_KEY"])]
        }
        "cloudflare-ai-gateway" => {
            let account = ask("accountId", "Enter your Cloudflare Account ID", "e.g. 1234567890abcdef1234567890abcdef");
            let gateway = ask("gatewayId", "Enter your Cloudflare AI Gateway ID", "e.g. my-gateway");
            let known = |key: &str, name: &str| has("baseURL") || has(key) || variable(&[name]).is_some();
            let form =
                [(account, known("accountId", CLOUDFLARE_ACCOUNT)), (gateway, known("gatewayId", CLOUDFLARE_GATEWAY))];
            let form = form.into_iter().filter(|(_, known)| !known).map(|(field, _)| field).collect();
            vec![key("Gateway API token", form), usual()]
        }
        "cloudflare-workers-ai" => {
            let account = ask("accountId", "Enter your Cloudflare Account ID", "e.g. 1234567890abcdef1234567890abcdef");
            let known = has("baseURL") || has("accountId") || variable(&[CLOUDFLARE_ACCOUNT]).is_some();
            let form = [account].into_iter().filter(|_| !known).collect();
            let tokens = ["CLOUDFLARE_API_KEY", "CLOUDFLARE_WORKERS_AI_TOKEN", "CLOUDFLARE_API_TOKEN"];
            vec![key("API key", form), names(&tokens)]
        }
        "google-vertex" => vec![
            Method::Key { label: None, form: None },
            names(&["GOOGLE_VERTEX_API_KEY"]),
            Method::External {
                id: GOOGLE,
                label: "Google Cloud credentials (gcloud auth or environment)",
                form: google(settings, home),
            },
        ],
        // The catalog also names variables here that hold an address and not a key.
        "databricks" => vec![Method::Key { label: None, form: None }, names(&["DATABRICKS_TOKEN"])],
        "neon" => vec![Method::Key { label: None, form: None }, names(&["NEON_AI_GATEWAY_TOKEN"])],
        "snowflake-cortex" => {
            let form = vec![ask("account", "Snowflake account", "myorg-myaccount")];
            vec![key("Paste PAT or bearer token", form), names(&["SNOWFLAKE_CORTEX_TOKEN", "SNOWFLAKE_CORTEX_PAT"])]
        }
        "opencode" => vec![key("API key (service account)", vec![]), usual()],
        _ => vec![Method::Key { label: None, form: None }, usual()],
    }
}

pub const AZURE_RESOURCE: [&str; 2] = ["AZURE_RESOURCE_NAME", "AZURE_COGNITIVE_SERVICES_RESOURCE_NAME"];
pub const CLOUDFLARE_ACCOUNT: &str = "CLOUDFLARE_ACCOUNT_ID";
pub const CLOUDFLARE_GATEWAY: &str = "CLOUDFLARE_GATEWAY_ID";
pub const GOOGLE_PROJECT: [&str; 4] =
    ["GOOGLE_VERTEX_PROJECT", "GOOGLE_CLOUD_PROJECT", "GCP_PROJECT", "GCLOUD_PROJECT"];
pub const GOOGLE_LOCATION: [&str; 3] = ["GOOGLE_VERTEX_LOCATION", "GOOGLE_CLOUD_LOCATION", "VERTEX_LOCATION"];

fn found(count: usize, what: &str, place: &str) -> String {
    match count {
        0 => format!("No {what}s found in your {place} configuration."),
        1 => format!("Found 1 {what} in your {place} configuration."),
        count => format!("Found {count} {what}s in your {place} configuration."),
    }
}

/// Asks for a profile of the AWS tools. Only their names are read.
fn profile(home: &Path) -> Field {
    static SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*\[([^\]\r\n]+)\]").unwrap());
    let file = |name: &str, usual: &str| env::var_os(name).map_or_else(|| home.join(".aws").join(usual), PathBuf::from);
    let config = std::fs::read_to_string(file("AWS_CONFIG_FILE", "config")).unwrap_or_default();
    let secrets = std::fs::read_to_string(file("AWS_SHARED_CREDENTIALS_FILE", "credentials")).unwrap_or_default();
    let sections = |text: &str| SECTION.captures_iter(text).map(|found| found[1].trim().to_owned()).collect::<Vec<_>>();
    // In the first file all but the default one are called "profile …".
    let named = sections(&config).into_iter().filter_map(|section| match section.as_str() {
        "default" => Some(section),
        _ => section.strip_prefix("profile ").map(|name| name.trim().to_owned()),
    });
    let known: BTreeSet<_> = named.chain(sections(&secrets)).filter(|name| !name.is_empty()).collect();
    let description = found(known.len(), "profile", "AWS");
    pick(ask("profile", "AWS profile", "Profile name"), description, known.into_iter().collect())
}

/// Asks for the project and the place of Vertex, with those that gcloud knows.
fn google(settings: &Fields, home: &Path) -> Vec<Field> {
    static PROJECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^project\s*=\s*(\S+)").unwrap());
    static REGION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^region\s*=\s*(\S+)").unwrap());
    let folder = env::var_os("CLOUDSDK_CONFIG").map_or_else(|| home.join(".config/gcloud"), PathBuf::from);
    let files = std::fs::read_dir(folder.join("configurations")).into_iter().flatten().flatten();
    let is_config = |file: &PathBuf| {
        file.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("config_"))
    };
    let mut files: Vec<_> = files.map(|file| file.path()).filter(is_config).collect();
    files.sort();
    let texts: Vec<_> = files.iter().filter_map(|file| std::fs::read_to_string(file).ok()).collect();
    let all = |pattern: &Regex| {
        texts
            .iter()
            .flat_map(|text| pattern.captures_iter(text).map(|found| found[1].to_owned()).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    let own = |key: &str, names: &[&str]| {
        settings.get(key).and_then(|value| value.as_str()).map(str::to_owned).or_else(|| variable(names))
    };
    let unique = |values: Vec<String>| values.into_iter().collect::<indexmap::IndexSet<_>>().into_iter().collect();
    let projects: Vec<String> = unique(own("project", &GOOGLE_PROJECT).into_iter().chain(all(&PROJECT)).collect());
    let usual = ["global", "us", "eu"].map(str::to_owned);
    let places: Vec<String> =
        unique(own("location", &GOOGLE_LOCATION).into_iter().chain(usual).chain(all(&REGION)).collect());
    let first = |known: &[String]| known.first().cloned().map(Into::into);
    let project = Field { default: first(&projects), ..ask("project", "Google Cloud project", "Project ID") };
    let place = Field { default: first(&places), ..ask("location", "Location", "Location") };
    let hint = "global serves the most models. Use us, eu, or a single region for data residency or regional quota.";
    vec![pick(project, found(projects.len(), "project", "gcloud"), projects), pick(place, hint.to_owned(), places)]
}

//! Lets the agent read a skill.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{Call, Failure, Output, Tool, arguments};
use crate::permission::Wish;
use crate::skill;

#[derive(Deserialize)]
#[serde(rename = "object")]
struct Input {
    id: String,
}

pub struct Skill;

#[async_trait]
impl Tool for Skill {
    fn name(&self) -> &'static str {
        "skill"
    }

    async fn run(&self, call: &Call<'_>, input: Value) -> Result<Output, Failure> {
        let Input { id } = arguments(self.name(), input)?;
        let known = skill::all(&call.turn.entries, &call.turn.engine.paths, call.turn.here());
        let skill = known.get(&id).ok_or_else(|| Failure::new(format!("Unable to load skill {id}")))?;
        let resources = vec![id];
        call.ask(Wish { action: "skill", save: resources.clone(), resources, metadata: None }).await?;
        let output = Output::text(skill.content()).with("name", skill.name.as_str());
        Ok(output.with("directory", skill.folder()).with("truncated", false))
    }
}

//! Personal word N-gram predictor backed by an embedded Norvig web prior.
//! Adapted from `oh-my-pi` (`crates/predict/src/ngram/mod.rs`, MIT License).

mod hygiene;
mod model;
mod query;
pub mod snapshot;
mod structures;
mod text;
mod vocab;
pub mod web;

pub use model::Params;

use crate::predict::{Query, Suggestion};

pub struct NgramPredictor {
    model: model::Model,
    query: query::QueryState,
    gate: Option<f32>,
}

impl NgramPredictor {
    pub fn new() -> anyhow::Result<Self> {
        Self::with_params(Params::default(), None)
    }

    pub fn with_params(params: Params, show_threshold: Option<f32>) -> anyhow::Result<Self> {
        let web = web::web_prior()?;
        Ok(Self {
            model: model::Model::new(params, web),
            query: query::QueryState::default(),
            gate: show_threshold,
        })
    }

    pub fn from_snapshot(bytes: &[u8]) -> anyhow::Result<Self> {
        let web = web::web_prior()?;
        let model = snapshot::decode(bytes, Params::default(), web)?;
        Ok(Self {
            model,
            query: query::QueryState::default(),
            gate: None,
        })
    }

    pub fn to_snapshot(&mut self) -> anyhow::Result<Vec<u8>> {
        self.model.prune_trigrams();
        snapshot::encode(&self.model)
    }

    pub fn complete(&mut self, query: &Query<'_>) -> Option<Suggestion> {
        let (suffix, confidence) = self
            .query
            .complete(&self.model, query.before, query.prefix)?;
        let confidence = confidence as f32;
        let gate = self.gate.unwrap_or(self.model.params.show_threshold);
        (confidence >= gate).then_some(Suggestion { suffix, confidence })
    }

    pub fn observe(&mut self, prompt: &str) {
        self.model.learn(prompt);
    }

    pub fn heap_bytes(&self) -> usize {
        self.model.heap_bytes() + self.query.heap_bytes()
    }
}

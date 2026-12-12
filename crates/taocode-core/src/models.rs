//! The model catalog, read from `/v1/models` at runtime.
//!
//! Prices are **never** hardcoded. Chutes rates move with Bittensor subnet
//! economics — observed changes within weeks — so a compiled-in table would
//! quietly start lying to users about what they are spending. The catalog is
//! fetched, and the cost meter reads from it.
//!
//! `input_cache_read` is optional in the API response. When a model omits it,
//! cached tokens are billed at the full input rate here. That overestimates
//! rather than underestimates, which is the right direction for a number a
//! user is budgeting against.

use serde::Deserialize;

use crate::errors::{Error, Result};

/// Dollars per million tokens, as the API reports them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input_per_mtok: f64,
    pub cache_read_per_mtok: f64,
    pub output_per_mtok: f64,
}

/// One model the API offers.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub context_length: u64,
    pub max_output: u64,
    pub price: Price,
    pub features: Vec<String>,
    /// Runs in a trusted execution environment, per the API.
    pub confidential: bool,
    /// What the model accepts: `text`, `image`, `video`.
    pub modalities: Vec<String>,
    /// Weight precision, when published: `fp8`, `fp4`, `mxfp4`.
    ///
    /// Kept because it is one of the few published facts that bears on how
    /// well a model follows instructions, and the picker has nothing else to
    /// go on. `fp4` is aggressive.
    pub quantization: Option<String>,
}

impl ModelInfo {
    /// Whether this model advertises tool calling.
    ///
    /// Every model observed advertises it, and every model tested in the
    /// Phase 0 gate honoured the advertisement — but "advertises" is all this
    /// checks, so it is a filter for the model picker, not a guarantee.
    pub fn supports_tools(&self) -> bool {
        self.features.iter().any(|f| f == "tools")
    }
}

/// Everything the API offers, in the order it reported.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub models: Vec<ModelInfo>,
}

impl Catalog {
    pub fn get(&self, id: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.id == id)
    }

    /// Price for `id`, or [`Error::UnknownModel`].
    pub fn price(&self, id: &str) -> Result<Price> {
        self.get(id)
            .map(|m| m.price)
            .ok_or_else(|| Error::UnknownModel(id.to_string()))
    }

    /// Models that advertise tool calling, cheapest input first.
    pub fn tool_capable(&self) -> Vec<&ModelInfo> {
        let mut v: Vec<_> = self.models.iter().filter(|m| m.supports_tools()).collect();
        v.sort_by(|a, b| {
            a.price
                .input_per_mtok
                .partial_cmp(&b.price.input_per_mtok)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        v
    }

    /// Models sorted the way a picker should show them: tool-capable first,
    /// then by input price ascending.
    pub fn for_picker(&self) -> Vec<&ModelInfo> {
        let mut v: Vec<_> = self.models.iter().collect();
        v.sort_by(|a, b| {
            b.supports_tools().cmp(&a.supports_tools()).then(
                a.price
                    .input_per_mtok
                    .partial_cmp(&b.price.input_per_mtok)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        v
    }

    /// Ids containing `needle`, case-insensitively. For "did you mean" and for
    /// letting a user type `glm` instead of the full `zai-org/GLM-5.3`.
    pub fn search(&self, needle: &str) -> Vec<&ModelInfo> {
        let n = needle.to_ascii_lowercase();
        self.models
            .iter()
            .filter(|m| m.id.to_ascii_lowercase().contains(&n))
            .collect()
    }

    /// Resolve the model to run with.
    ///
    /// `requested` is whatever the user asked for — a CLI flag, a settings
    /// file, or nothing. Resolution order is caller-decided: pass the already
    /// collapsed preference. `None` means "use the shipped default".
    ///
    /// Accepts an unambiguous partial id, so `glm-5.3` and `GLM` both reach
    /// `zai-org/GLM-5.3` while an ambiguous prefix is refused rather than
    /// guessed — silently running a different, possibly pricier model than the
    /// user meant is worse than making them type more.
    ///
    /// A model that does not advertise tool calling is refused: this is an
    /// agent, and without tools it cannot read a file or run a command, so
    /// letting it through would produce a confusing failure much later.
    pub fn resolve(&self, requested: Option<&str>) -> Result<&ModelInfo> {
        let wanted = requested.unwrap_or(crate::DEFAULT_MODEL).trim();
        if wanted.is_empty() {
            return self.resolve(None);
        }

        let exact = self.get(wanted);
        let chosen = match exact {
            Some(m) => m,
            None => {
                let hits = self.search(wanted);
                match hits.len() {
                    1 => hits[0],
                    0 => {
                        let mut names: Vec<_> = self
                            .tool_capable()
                            .iter()
                            .take(5)
                            .map(|m| m.id.clone())
                            .collect();
                        if names.is_empty() {
                            names.push("(none advertised tool support)".to_string());
                        }
                        return Err(Error::Endpoint(format!(
                            "no model matches {wanted:?}. Try one of: {}",
                            names.join(", ")
                        )));
                    }
                    _ => {
                        let names: Vec<_> = hits.iter().take(8).map(|m| m.id.as_str()).collect();
                        return Err(Error::Endpoint(format!(
                            "{wanted:?} is ambiguous between {} — be more specific",
                            names.join(", ")
                        )));
                    }
                }
            }
        };

        if !chosen.supports_tools() {
            return Err(Error::Endpoint(format!(
                "{} does not advertise tool calling, so it cannot run as the agent model. \
                 Pick one of: {}",
                chosen.id,
                self.tool_capable()
                    .iter()
                    .take(5)
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }

        Ok(chosen)
    }

    /// Parse a `/v1/models` body.
    ///
    /// A single malformed entry is skipped rather than failing the whole
    /// catalog: one bad model on a fleet of independently served ones should
    /// not make the app unusable.
    pub fn parse(body: &str) -> Result<Self> {
        let raw: RawList =
            serde_json::from_str(body).map_err(|e| Error::Malformed(format!("model list: {e}")))?;
        let models = raw.data.into_iter().filter_map(|m| m.into_info()).collect();
        Ok(Self { models })
    }
}

// --- wire shapes, private --------------------------------------------------

#[derive(Deserialize)]
struct RawList {
    #[serde(default)]
    data: Vec<RawModel>,
}

#[derive(Deserialize)]
struct RawModel {
    id: String,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    max_model_len: Option<u64>,
    #[serde(default)]
    max_output_length: Option<u64>,
    #[serde(default)]
    price: Option<RawPrice>,
    #[serde(default)]
    supported_features: Option<Vec<String>>,
    #[serde(default)]
    confidential_compute: Option<bool>,
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
    #[serde(default)]
    quantization: Option<String>,
}

#[derive(Deserialize)]
struct RawPrice {
    #[serde(default)]
    input: Option<RawAmount>,
    #[serde(default)]
    input_cache_read: Option<RawAmount>,
    #[serde(default)]
    output: Option<RawAmount>,
}

#[derive(Deserialize)]
struct RawAmount {
    #[serde(default)]
    usd: Option<f64>,
}

impl RawModel {
    fn into_info(self) -> Option<ModelInfo> {
        let p = self.price?;
        let input = p.input.and_then(|a| a.usd)?;
        let output = p.output.and_then(|a| a.usd)?;
        // No cache-read rate published: bill cached tokens at the full input
        // rate. Overestimates, which is the safe direction for a budget.
        let cache_read = p.input_cache_read.and_then(|a| a.usd).unwrap_or(input);
        Some(ModelInfo {
            id: self.id,
            context_length: self.context_length.or(self.max_model_len).unwrap_or(0),
            max_output: self.max_output_length.unwrap_or(0),
            price: Price {
                input_per_mtok: input,
                cache_read_per_mtok: cache_read,
                output_per_mtok: output,
            },
            features: self.supported_features.unwrap_or_default(),
            confidential: self.confidential_compute.unwrap_or(false),
            modalities: self.input_modalities.unwrap_or_default(),
            quantization: self.quantization.filter(|q| !q.is_empty()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from a real `/v1/models` response.
    const SAMPLE: &str = r#"{"object":"list","data":[
      {"id":"zai-org/GLM-5.3","context_length":1048576,"max_output_length":131072,
       "price":{"input":{"usd":1.225,"tao":0.008},"output":{"usd":3.85,"tao":0.026},
                "input_cache_read":{"usd":0.245,"tao":0.0016}},
       "supported_features":["json_mode","structured_outputs","tools","reasoning"]},
      {"id":"no-cache-rate/model","context_length":262144,"max_output_length":65536,
       "price":{"input":{"usd":2.0},"output":{"usd":6.0}},
       "supported_features":["tools"]},
      {"id":"cheap/thing","context_length":262144,"max_output_length":65536,
       "price":{"input":{"usd":0.024},"output":{"usd":0.0965},
                "input_cache_read":{"usd":0.002}},
       "supported_features":[]},
      {"id":"broken/no-price","context_length":1000}
    ]}"#;

    #[test]
    fn parses_real_shape() {
        let c = Catalog::parse(SAMPLE).unwrap();
        // The priceless entry is dropped, not fatal.
        assert_eq!(c.models.len(), 3, "entry without a price should be skipped");
        let glm = c.get("zai-org/GLM-5.3").unwrap();
        assert_eq!(glm.context_length, 1_048_576);
        assert_eq!(glm.max_output, 131_072);
        assert_eq!(glm.price.input_per_mtok, 1.225);
        assert_eq!(glm.price.cache_read_per_mtok, 0.245);
        assert_eq!(glm.price.output_per_mtok, 3.85);
        assert!(glm.supports_tools());
    }

    #[test]
    fn missing_cache_rate_falls_back_to_input_rate() {
        let c = Catalog::parse(SAMPLE).unwrap();
        let m = c.get("no-cache-rate/model").unwrap();
        assert_eq!(
            m.price.cache_read_per_mtok, 2.0,
            "must overestimate, not treat as free"
        );
    }

    #[test]
    fn unknown_model_is_an_error_not_a_zero_price() {
        let c = Catalog::parse(SAMPLE).unwrap();
        // Silently returning a zero price would make the cost meter read $0.00
        // forever, which is worse than refusing.
        assert!(matches!(c.price("nope/nope"), Err(Error::UnknownModel(_))));
    }

    #[test]
    fn tool_capable_filters_and_sorts_by_input_price() {
        let c = Catalog::parse(SAMPLE).unwrap();
        let ids: Vec<_> = c.tool_capable().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["zai-org/GLM-5.3", "no-cache-rate/model"]);
    }

    #[test]
    fn resolve_defaults_when_nothing_is_requested() {
        // The sample catalog has no GLM-5.3 under its exact default id in some
        // orderings, so assert against what the constant actually resolves to.
        let c = Catalog::parse(SAMPLE).unwrap();
        let m = c.resolve(None).unwrap();
        assert_eq!(m.id, crate::DEFAULT_MODEL);
    }

    #[test]
    fn resolve_accepts_an_unambiguous_partial_id() {
        let c = Catalog::parse(SAMPLE).unwrap();
        assert_eq!(c.resolve(Some("GLM-5.3")).unwrap().id, "zai-org/GLM-5.3");
        assert_eq!(c.resolve(Some("glm")).unwrap().id, "zai-org/GLM-5.3");
    }

    #[test]
    fn resolve_refuses_an_ambiguous_partial_rather_than_guessing() {
        // Running a pricier model than the user meant is worse than an error.
        let c = Catalog::parse(SAMPLE).unwrap();
        // "/" appears in every id in the sample, so this is genuinely ambiguous.
        let e = c.resolve(Some("/")).unwrap_err().to_string();
        assert!(e.contains("ambiguous"), "{e}");
        assert!(e.contains("be more specific"), "{e}");
    }

    #[test]
    fn resolve_rejects_a_model_without_tool_support() {
        // `cheap/thing` has an empty feature list. An agent on it cannot read
        // a file, so failing here beats failing confusingly mid-task.
        let c = Catalog::parse(SAMPLE).unwrap();
        let e = c.resolve(Some("cheap/thing")).unwrap_err().to_string();
        assert!(e.contains("does not advertise tool calling"), "{e}");
    }

    #[test]
    fn resolve_suggests_alternatives_when_nothing_matches() {
        let c = Catalog::parse(SAMPLE).unwrap();
        let e = c.resolve(Some("gpt-9")).unwrap_err().to_string();
        assert!(e.contains("no model matches"), "{e}");
        assert!(
            e.contains("GLM-5.3"),
            "error should suggest a usable model: {e}"
        );
    }

    #[test]
    fn blank_request_falls_back_to_the_default() {
        let c = Catalog::parse(SAMPLE).unwrap();
        assert_eq!(c.resolve(Some("   ")).unwrap().id, crate::DEFAULT_MODEL);
    }

    #[test]
    fn picker_puts_tool_capable_models_first() {
        let c = Catalog::parse(SAMPLE).unwrap();
        let ids: Vec<_> = c.for_picker().iter().map(|m| m.id.as_str()).collect();
        // cheap/thing is cheapest but has no tools, so it must not lead.
        assert_eq!(ids.last(), Some(&"cheap/thing"));
        assert!(c.get(ids[0]).unwrap().supports_tools());
    }

    #[test]
    fn search_is_case_insensitive() {
        let c = Catalog::parse(SAMPLE).unwrap();
        assert_eq!(c.search("ZAI-ORG").len(), 1);
        assert_eq!(c.search("nonexistent").len(), 0);
    }

    #[test]
    fn empty_list_is_not_an_error() {
        let c = Catalog::parse(r#"{"object":"list","data":[]}"#).unwrap();
        assert!(c.models.is_empty());
    }

    #[test]
    fn garbage_body_is_an_error() {
        assert!(Catalog::parse("not json at all").is_err());
    }
}

/// What can honestly be said about a model in a picker.
///
/// Chutes publishes no description, so nothing here is prose about what a
/// model is "good at" — that would be invented. Every field is either a
/// published fact or something Tao Code measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProfile {
    /// Short facts, e.g. "1.0M context", "vision", "5x cache discount".
    pub facts: Vec<String>,
    /// Things a user should know before trusting it with shell access.
    pub concerns: Vec<String>,
}

/// Marks a third-party finetune with its safety training removed.
///
/// These are published on Chutes alongside the originals and are easy to pick
/// by accident from an alphabetical list. Tao Code runs shell commands and
/// edits files on the user's machine, so "this one had its refusals trained
/// out by someone unaffiliated with the model's authors" is a fact the picker
/// has to carry. It is not a judgement about whether to use one.
fn is_safety_stripped(id: &str) -> bool {
    let lower = id.to_lowercase();
    ["uncensored", "heretic", "abliterated", "unaligned"]
        .iter()
        .any(|m| lower.contains(m))
}

/// Rounds a token count to something a person reads at a glance.
fn tokens_short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", n / 1_000)
    } else {
        n.to_string()
    }
}

impl ModelInfo {
    /// Whether this model accepts images.
    pub fn has_vision(&self) -> bool {
        self.modalities.iter().any(|m| m == "image")
    }

    /// How much cheaper a cached input token is than a fresh one.
    ///
    /// Worth surfacing because it dominates the bill on a long conversation:
    /// a measured 51-tool run cost $0.0022 at a 99% cache hit against $0.0051
    /// at 25%.
    pub fn cache_discount(&self) -> Option<f64> {
        let p = &self.price;
        if p.cache_read_per_mtok <= 0.0 || p.cache_read_per_mtok >= p.input_per_mtok {
            return None;
        }
        Some(p.input_per_mtok / p.cache_read_per_mtok)
    }

    /// The facts and the warnings, for a picker.
    pub fn profile(&self) -> ModelProfile {
        let mut facts = vec![format!("{} context", tokens_short(self.context_length))];
        if self.max_output > 0 {
            facts.push(format!("{} output", tokens_short(self.max_output)));
        }
        if self.has_vision() {
            facts.push("vision".to_string());
        }
        if let Some(d) = self.cache_discount() {
            facts.push(format!("{d:.0}x cache discount"));
        }
        if self.confidential {
            facts.push("confidential compute".to_string());
        }

        let mut concerns = Vec::new();
        if is_safety_stripped(&self.id) {
            concerns.push(
                "A third party removed this model's safety training. Tao Code runs shell \
                 commands and edits files."
                    .to_string(),
            );
        }
        match self.quantization.as_deref() {
            // fp4 is aggressive. It is one of the few published facts that
            // bears on instruction-following, which is what a tool loop needs.
            Some(q) if q.contains("fp4") => concerns.push(format!(
                "Heavily quantised ({q}), which can hurt how reliably it follows a tool schema."
            )),
            _ => {}
        }
        if !self.supports_tools() {
            concerns
                .push("Does not advertise tool calling, so the agent loop will not work.".into());
        }

        ModelProfile { facts, concerns }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            context_length: 1_049_000,
            max_output: 131_000,
            price: Price {
                input_per_mtok: 1.225,
                cache_read_per_mtok: 0.245,
                output_per_mtok: 3.85,
            },
            features: vec!["tools".into()],
            confidential: false,
            modalities: vec!["text".into()],
            quantization: None,
        }
    }

    #[test]
    fn the_facts_are_facts_and_not_opinions() {
        let p = model("zai-org/GLM-5.3").profile();
        assert_eq!(
            p.facts,
            vec!["1.0M context", "131k output", "5x cache discount"]
        );
        assert!(p.concerns.is_empty());
    }

    #[test]
    fn a_safety_stripped_finetune_is_called_out() {
        // The real risk: these sit next to the originals in an alphabetical
        // list and are easy to pick by accident.
        for id in [
            "dealignai/GLM-5.3-Flash-UNCENSORED-TEE",
            "coder3101/gemma-4-31B-it-heretic-TEE",
            "orcarouter/Qwen3.8-27B-Uncensored-TEE",
        ] {
            let p = model(id).profile();
            assert!(
                p.concerns.iter().any(|c| c.contains("safety training")),
                "{id} was not flagged"
            );
        }
    }

    #[test]
    fn an_ordinary_model_is_not_flagged_as_stripped() {
        for id in [
            "zai-org/GLM-5.3",
            "Qwen/Qwen4-Max",
            "moonshotai/Kimi-K3-TEE",
        ] {
            assert!(model(id).profile().concerns.is_empty(), "{id}");
        }
    }

    #[test]
    fn heavy_quantisation_is_surfaced() {
        let mut m = model("google/gemma-4-26B-A4B-it-TEE");
        m.quantization = Some("fp4".into());
        assert!(
            m.profile().concerns.iter().any(|c| c.contains("quantised")),
            "fp4 should be surfaced"
        );

        m.quantization = Some("fp8".into());
        assert!(
            m.profile().concerns.is_empty(),
            "fp8 is ordinary and should not be a warning"
        );
    }

    #[test]
    fn no_cache_discount_is_reported_when_there_is_none() {
        let mut m = model("x");
        m.price.cache_read_per_mtok = m.price.input_per_mtok;
        assert_eq!(m.cache_discount(), None);
        assert!(!m.profile().facts.iter().any(|f| f.contains("cache")));
    }

    #[test]
    fn vision_and_confidential_compute_are_reported() {
        let mut m = model("moonshotai/Kimi-K3-TEE");
        m.modalities = vec!["text".into(), "image".into(), "video".into()];
        m.confidential = true;
        let facts = m.profile().facts;
        assert!(facts.contains(&"vision".to_string()));
        assert!(facts.contains(&"confidential compute".to_string()));
    }

    #[test]
    fn a_model_without_tool_calling_is_called_unusable() {
        let mut m = model("x");
        m.features = vec!["json_mode".into()];
        assert!(
            m.profile()
                .concerns
                .iter()
                .any(|c| c.contains("agent loop")),
            "the picker must say the loop will not work"
        );
    }
}

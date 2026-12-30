use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{anyhow, Context};
use serde::Deserialize;

use super::decider::{
    DeciderAnswer, DeciderEscape, DeciderInput, DeciderInputSource, DeciderMode, FieldDecider,
    Stability, DEFAULT_MAX_BYTES, DEFAULT_THRESHOLD,
};
use super::types::ValidateTemplate;
use super::types::{
    default_failure_policy, ActionDecl, CompiledTemplate, FailurePolicy, FieldSchema, Gate,
    MaterializeChildrenSpec, PollSpec, PollingConfig, TemplateState, Transition, VariableDecl,
    DEFAULT_PENDING_EXIT_CODE, GATE_TYPE_CHILDREN_COMPLETE, GATE_TYPE_COMMAND,
    GATE_TYPE_CONTEXT_EXISTS, GATE_TYPE_CONTEXT_MATCHES, GATE_TYPE_DECIDER_CHECK,
    GATE_TYPE_REQUEST_LEG, SUPPORTED_GATE_TYPES,
};
use super::variables::VariableDeclExt;

/// YAML front-matter structure of a template source file.
#[derive(Debug, Deserialize)]
struct SourceFrontmatter {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    initial_state: String,
    #[serde(default)]
    variables: HashMap<String, SourceVariable>,
    #[serde(default)]
    states: HashMap<String, SourceState>,
    #[serde(default)]
    pass_env: Vec<String>,
    #[serde(default)]
    review_vocabulary: crate::template::types::ReviewVocabulary,
}

/// YAML front-matter view of a variable declaration.
///
/// `deny_unknown_fields` so a misspelled constraint (`valuez:`) fails
/// compilation instead of being dropped, which would leave the variable
/// unconstrained without anyone noticing. `values` and `pattern` are
/// `Option` so an explicitly empty declaration is told apart from an omitted
/// one and refused.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SourceVariable {
    #[serde(default)]
    description: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: String,
    #[serde(default)]
    values: Option<Vec<String>>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    rebind: bool,
}

/// YAML front-matter view of a single state.
///
/// `#[serde(deny_unknown_fields)]` is applied here (but NOT on
/// `CompiledTemplate::TemplateState`) so that typos or unknown keys in
/// template source are caught at compile time, while the compile cache
/// remains forward-compatible with newer binaries that may add fields.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SourceState {
    #[serde(default)]
    transitions: Vec<SourceTransition>,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    gates: HashMap<String, SourceGate>,
    #[serde(default)]
    accepts: HashMap<String, SourceFieldSchema>,
    #[serde(default)]
    integration: Option<String>,
    #[serde(default)]
    default_action: Option<SourceActionDecl>,
    #[serde(default)]
    materialize_children: Option<SourceMaterializeChildrenSpec>,
    #[serde(default)]
    failure: bool,
    #[serde(default)]
    skipped_marker: bool,
    #[serde(default)]
    skip_if: Option<HashMap<String, serde_json::Value>>,
    /// A terminal state's declared result. Values stay YAML values here so
    /// a mapping or sequence can be reported by name rather than as a serde
    /// type error; scalars are converted to strings in `compile`.
    #[serde(default)]
    result: Option<BTreeMap<String, serde_yaml_ng::Value>>,
    /// Context keys cleared on every entry into the state after the first.
    /// An `Option` so an explicit empty list can be refused rather than
    /// read as "not declared".
    #[serde(default)]
    clear_on_entry: Option<Vec<String>>,
    /// Rules the state's directive carries. Kept as a YAML value so a value
    /// that isn't a list of entries, an unknown key and a missing field each
    /// get their own coded error rather than serde's.
    #[serde(default)]
    directive_rules: Option<serde_yaml_ng::Value>,
    /// What a session in this state waits for, recorded by the engine on
    /// entry (DESIGN-declared-waits.md, Decision 3). An `Option` so an
    /// explicit empty list can be refused rather than read as "not
    /// declared".
    #[serde(default)]
    wait: Option<Vec<SourceWaitItem>>,
    /// The state's readable name. Kept as a YAML value, with `title:` and
    /// nothing after it kept apart from no `title:` at all, so an empty one
    /// and one that isn't text are refused naming the state.
    #[serde(default, deserialize_with = "given_value")]
    title: Option<serde_yaml_ng::Value>,
}

/// A field that is there, whatever its value: `Some(Null)` for a key with
/// nothing after it, which an `Option` alone reads as absent.
fn given_value<'de, D>(deserializer: D) -> Result<Option<serde_yaml_ng::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_yaml_ng::Value::deserialize(deserializer).map(Some)
}

/// A state's `title:` as text. What the text may hold is checked with the
/// rest of the compiled template ([`super::title`]).
fn compile_title(
    state_name: &str,
    value: &Option<serde_yaml_ng::Value>,
) -> anyhow::Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(serde_yaml_ng::Value::String(title)) => Ok(Some(title.clone())),
        Some(serde_yaml_ng::Value::Null) => Err(anyhow!(super::title::empty_title(state_name))),
        Some(_) => Err(anyhow!(
            "state {:?}: title must be text\n  \
             remedy: put the title in quotes",
            state_name
        )),
    }
}

/// YAML front-matter view of one `wait:` item: its kind, every target field
/// any kind takes, and the signal. Which fields a kind takes is checked in
/// `compile` ([`crate::waits::validate::check_template_items`]); a field no
/// kind takes is refused here.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceWaitItem {
    #[serde(default)]
    kind: Option<serde_json::Value>,
    #[serde(default, rename = "ref")]
    reference: Option<serde_json::Value>,
    #[serde(default)]
    checks: Option<serde_json::Value>,
    #[serde(default)]
    sessions: Option<serde_json::Value>,
    #[serde(default)]
    children: Option<serde_json::Value>,
    #[serde(default)]
    needs: Option<serde_json::Value>,
    #[serde(default)]
    event: Option<serde_json::Value>,
    #[serde(default)]
    at: Option<serde_json::Value>,
    #[serde(default)]
    task: Option<serde_json::Value>,
    #[serde(default)]
    signal: Option<serde_json::Value>,
}

impl SourceWaitItem {
    /// The item as JSON, holding only the fields the source gave, in a fixed
    /// order.
    fn to_json(&self) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        for (field, value) in [
            ("kind", &self.kind),
            ("ref", &self.reference),
            ("checks", &self.checks),
            ("sessions", &self.sessions),
            ("children", &self.children),
            ("needs", &self.needs),
            ("event", &self.event),
            ("at", &self.at),
            ("task", &self.task),
            ("signal", &self.signal),
        ] {
            if let Some(value) = value {
                obj.insert(field.to_string(), value.clone());
            }
        }
        serde_json::Value::Object(obj)
    }
}

/// Lower a state's `wait:` items, refusing an empty list, a wait on a
/// terminal state, and any item [`crate::waits::validate::check_template_items`]
/// refuses. Every error names the state.
fn compile_wait(
    state_name: &str,
    terminal: bool,
    items: &Option<Vec<SourceWaitItem>>,
) -> anyhow::Result<Vec<super::types::WaitItemSpec>> {
    let Some(items) = items else {
        return Ok(Vec::new());
    };
    let refuse = |what: String, remedy: &str| {
        anyhow!(
            "state {:?}: wait: {}\n  remedy: {}",
            state_name,
            what,
            remedy
        )
    };
    if items.is_empty() {
        return Err(refuse(
            "the list is empty".to_string(),
            "list what the state waits for, or remove the field",
        ));
    }
    if terminal {
        return Err(refuse(
            "a terminal state can't wait; reaching it ends the session's wait".to_string(),
            "move the wait to the state before the terminal one",
        ));
    }
    let value = serde_json::Value::Array(items.iter().map(SourceWaitItem::to_json).collect());
    crate::waits::validate::check_template_items(&value).map_err(|e| {
        refuse(
            e,
            "give each item a known kind and that kind's target fields \
             (see the koto-author skill's template format)",
        )
    })?;
    serde_json::from_value(value).map_err(|e| refuse(e.to_string(), "fix the item"))
}

/// YAML front-matter view of a `materialize_children` hook.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceMaterializeChildrenSpec {
    #[serde(default)]
    from_field: String,
    #[serde(default)]
    default_template: String,
    #[serde(default = "default_failure_policy")]
    failure_policy: FailurePolicy,
}

/// Action declaration in source YAML.
#[derive(Debug, Deserialize)]
struct SourceActionDecl {
    #[serde(default)]
    command: String,
    #[serde(default)]
    working_dir: String,
    #[serde(default)]
    requires_confirmation: bool,
    #[serde(default)]
    polling: Option<SourcePollingConfig>,
    #[serde(default)]
    fallback: Option<String>,
    #[serde(default)]
    capture_stdout_as: Option<String>,
    #[serde(default)]
    capture_allow_empty: bool,
    #[serde(default)]
    pool: Option<String>,
    #[serde(default)]
    background: bool,
    /// Kept as a YAML value so a value that isn't a whole number is refused
    /// with the state's name rather than serde's type error.
    #[serde(default)]
    timeout_secs: Option<serde_yaml_ng::Value>,
}

/// Pool settings that belong to the operator's config, never to a template
/// (PRD-host-resource-pools.md R2): a template names a pool, the user's koto
/// config sizes it.
const POOL_CONFIG_KEYS: &[&str] = &["size", "claim_secs", "lapse_secs", "wait_secs"];

/// Refuse a pool setting written under a state or its `default_action`,
/// naming the state and the key. Run on the raw front-matter before the
/// typed parse, because the typed parse ignores unknown `default_action`
/// keys and reports an unknown state key without saying it is a pool
/// setting.
fn refuse_pool_settings_in_states(frontmatter: &str) -> anyhow::Result<()> {
    let Ok(raw) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(frontmatter) else {
        // The typed parse reports the syntax error.
        return Ok(());
    };
    let Some(states) = raw.get("states").and_then(|s| s.as_mapping()) else {
        return Ok(());
    };
    for (name, state) in states {
        let name = name.as_str().unwrap_or("?");
        let mut tables = vec![("", state)];
        if let Some(action) = state.get("default_action") {
            tables.push(("default_action ", action));
        }
        for (prefix, table) in tables {
            let Some(map) = table.as_mapping() else {
                continue;
            };
            for key in POOL_CONFIG_KEYS {
                if map.contains_key(*key) {
                    return Err(anyhow!(
                        "state {:?}: {}{} is a pool setting and can't be set in a template\n  \
                         remedy: remove it; the operator sizes a pool in the user's koto \
                         config, as `[pools.<name>] {} = ...`",
                        name,
                        prefix,
                        key,
                        key
                    ));
                }
            }
        }
    }
    Ok(())
}

/// A source `timeout_secs` as a whole number, or an error naming the state.
fn compile_action_timeout(
    state_name: &str,
    value: &Option<serde_yaml_ng::Value>,
) -> anyhow::Result<Option<u32>> {
    let Some(value) = value else {
        return Ok(None);
    };
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .map(Some)
        .ok_or_else(|| {
            anyhow!(
                "state {:?}: default_action timeout_secs must be a whole number from 1 to {}",
                state_name,
                crate::template::types::MAX_ACTION_TIMEOUT_SECS
            )
        })
}

/// Polling configuration in source YAML.
#[derive(Debug, Deserialize)]
struct SourcePollingConfig {
    #[serde(default)]
    interval_secs: u32,
    #[serde(default)]
    timeout_secs: u32,
}

/// A transition in source YAML:
/// `{target: "done", when: {field: value}, context_assignments: {key: value}}`.
///
/// Unknown keys are collected rather than refused by serde, so the error can
/// name the state and the target the typo sits on (`compile_transition`). They
/// used to be dropped silently, which is how every `context_assignments` block
/// written before koto#204 compiled and never ran.
#[derive(Debug, Deserialize)]
struct SourceTransition {
    target: String,
    #[serde(default)]
    when: Option<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    context_assignments: Option<HashMap<String, serde_json::Value>>,
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// Fields a source transition may declare, for the unknown-field message.
const SOURCE_TRANSITION_FIELDS: &[&str] = &["target", "when", "context_assignments"];

/// Convert one source transition, refusing unknown keys and non-scalar
/// assignment values. Reference checks that need the rest of the template
/// (declared evidence fields, gates, variables) run in
/// `CompiledTemplate::validate`.
fn compile_transition(state_name: &str, st: &SourceTransition) -> anyhow::Result<Transition> {
    if let Some(field) = st.unknown.keys().next() {
        return Err(anyhow!(
            "state {:?} transition to {:?}: unknown field {:?}; expected one of: {}",
            state_name,
            st.target,
            field,
            SOURCE_TRANSITION_FIELDS.join(", ")
        ));
    }
    let mut context_assignments: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in st.context_assignments.iter().flatten() {
        let rendered = match value {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Bool(_) | serde_json::Value::Number(_) => value.to_string(),
            serde_json::Value::Null => {
                return Err(anyhow!(
                    "state {:?} transition to {:?}: context_assignments {:?} has no value; \
                     write a string (use \"\" for an empty value)",
                    state_name,
                    st.target,
                    key
                ));
            }
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                return Err(anyhow!(
                    "state {:?} transition to {:?}: context_assignments {:?} must be a string, not {}",
                    state_name,
                    st.target,
                    key,
                    if value.is_array() {
                        "a sequence"
                    } else {
                        "a mapping"
                    }
                ));
            }
        };
        context_assignments.insert(key.clone(), rendered);
    }
    Ok(Transition {
        target: st.target.clone(),
        when: st
            .when
            .as_ref()
            .map(|w| w.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        context_assignments,
    })
}

/// Field schema in source YAML for an `accepts` block.
#[derive(Debug, Deserialize)]
struct SourceFieldSchema {
    #[serde(rename = "type")]
    field_type: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    values: Vec<String>,
    #[serde(default)]
    description: String,
    /// Optional decider declaration. `SourceFieldSchema` itself stays lenient
    /// (no `deny_unknown_fields`), which is what lets koto v0.12.2 drop this
    /// whole block silently; the structs inside the block are strict, so a
    /// typo in it fails on a current koto.
    #[serde(default)]
    decider: Option<SourceDecider>,
}

/// A field-level `decider` block in source YAML.
///
/// See docs/designs/current/DESIGN-jev-decision-offload.md, Decision 1. Modes are
/// read as strings and input sources as two optional keys, so that an unknown
/// mode or an input naming both or neither source reaches lowering and fails
/// with its own `E-DECIDER-*` code rather than a generic parse error.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceDecider {
    /// The author's level, read as any value so that an empty or misspelled
    /// one fails with its own code. `Some` whenever the key is written.
    #[serde(default, deserialize_with = "present_as_some")]
    stability: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    answers: SourceDeciderAnswers,
    /// `Some` whenever the key is written at all, even as `escape: ~`, so a
    /// boolean field can't carry an escape key that lowering fails to see.
    #[serde(default, deserialize_with = "present_as_some")]
    escape: Option<SourceDeciderEscape>,
    #[serde(default)]
    inputs: Vec<SourceDeciderInput>,
}

/// One entry of a `decider.answers` map.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SourceDeciderAnswer {
    #[serde(default)]
    description: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    threshold: Option<f64>,
}

/// `decider.escape` in source YAML.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SourceDeciderEscape {
    #[serde(default)]
    value: String,
    #[serde(default)]
    description: String,
}

/// One entry of `decider.inputs` in source YAML.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceDeciderInput {
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    var: Option<String>,
    #[serde(default)]
    label: String,
    #[serde(default)]
    max_bytes: Option<u32>,
}

/// The `answers` map, kept as written (in order, duplicates included) so that
/// lowering can report a duplicate rather than serde silently keeping one.
///
/// Keys may be written as YAML booleans: a boolean field's answers are
/// naturally spelled `true:` and `false:`, which YAML parses as booleans, not
/// strings.
#[derive(Debug, Default)]
struct SourceDeciderAnswers(Vec<(String, SourceDeciderAnswer)>);

impl<'de> Deserialize<'de> for SourceDeciderAnswers {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct AnswersVisitor;
        impl<'de> serde::de::Visitor<'de> for AnswersVisitor {
            type Value = SourceDeciderAnswers;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a map from each value to its answer")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(AnswerKey(key)) = map.next_key()? {
                    let answer: SourceDeciderAnswer = map.next_value()?;
                    entries.push((key, answer));
                }
                Ok(SourceDeciderAnswers(entries))
            }
        }
        d.deserialize_map(AnswersVisitor)
    }
}

/// An `answers` key: a string, or a YAML boolean or integer rendered as the
/// string evidence would carry.
struct AnswerKey(String);

impl<'de> Deserialize<'de> for AnswerKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl serde::de::Visitor<'_> for KeyVisitor {
            type Value = AnswerKey;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a value name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<AnswerKey, E> {
                Ok(AnswerKey(v.to_string()))
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<AnswerKey, E> {
                Ok(AnswerKey(v.to_string()))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<AnswerKey, E> {
                Ok(AnswerKey(v.to_string()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<AnswerKey, E> {
                Ok(AnswerKey(v.to_string()))
            }
        }
        d.deserialize_any(KeyVisitor)
    }
}

/// Deserialize a present key as `Some`, treating an explicit null as the
/// type's default rather than as absence. Paired with `#[serde(default)]`,
/// only a missing key yields `None`.
fn present_as_some<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Some(Option::<T>::deserialize(d)?.unwrap_or_default()))
}

/// Read a use's `stability`; `at` names the use in the message.
fn parse_stability(at: &str, value: &serde_yaml_ng::Value) -> anyhow::Result<Stability> {
    value.as_str().and_then(Stability::parse).ok_or_else(|| {
        anyhow!(
            "validation error: E-CLASSIFIER-STABILITY: {}: stability must be one of {}, found \
             {:?}\n  \
             remedy: write stable to let its answers act, or experimental to keep them from acting",
            at,
            Stability::NAMES.join(", "),
            value
        )
    })
}

/// Lower a source `decider` block, resolving every default.
///
/// Only the rules the compiled types can't represent fail here: an unknown
/// mode string (`E-DECIDER-MODE`) and an input naming both or neither of
/// `context` and `var` (`E-DECIDER-INPUT`), plus a duplicated answer key
/// (`E-DECIDER-ANSWERS`), which a map can't hold, and an unknown `stability`
/// or a mode other than `never` beside one (`E-CLASSIFIER-STABILITY`).
/// Everything else is checked
/// on the compiled form by `CompiledTemplate::validate`, so a compiled
/// template loaded from the cache gets the same checks.
fn lower_decider(
    state_name: &str,
    field_name: &str,
    source: &SourceDecider,
) -> anyhow::Result<FieldDecider> {
    let stability = source
        .stability
        .as_ref()
        .map(|v| parse_stability(&format!("state {:?} field {:?}", state_name, field_name), v))
        .transpose()?;
    let mut answers: BTreeMap<String, DeciderAnswer> = BTreeMap::new();
    for (value, sa) in &source.answers.0 {
        let mode = match &sa.mode {
            None => DeciderMode::DEFAULT,
            Some(m) => DeciderMode::parse(m).ok_or_else(|| {
                anyhow!(
                    "validation error: E-DECIDER-MODE: state {:?} field {:?} value {:?}: \
                     unknown mode {:?}; a mode is one of {}\n  \
                     remedy: use one of those modes, or omit mode for {}",
                    state_name,
                    field_name,
                    value,
                    m,
                    DeciderMode::NAMES.join(", "),
                    DeciderMode::DEFAULT
                )
            })?,
        };
        if stability.is_some() && sa.mode.is_some() && mode != DeciderMode::Never {
            return Err(anyhow!(
                "validation error: E-CLASSIFIER-STABILITY: state {:?} field {:?} value {:?}: \
                 mode {} beside a stability; the level decides whether answers act\n  \
                 remedy: remove the mode; stable lets the answers act and experimental doesn't, \
                 and mode never keeps a single answer from acting",
                state_name,
                field_name,
                value,
                mode
            ));
        }
        let lowered = DeciderAnswer {
            description: sa.description.clone(),
            mode: stability.is_none().then_some(mode),
            threshold: sa.threshold.unwrap_or(DEFAULT_THRESHOLD),
            never: stability.is_some() && mode == DeciderMode::Never,
        };
        if answers.insert(value.clone(), lowered).is_some() {
            return Err(anyhow!(
                "validation error: E-DECIDER-ANSWERS: state {:?} field {:?} value {:?}: \
                 the value has more than one entry under answers\n  \
                 remedy: keep one entry per value",
                state_name,
                field_name,
                value
            ));
        }
    }

    let mut inputs = Vec::with_capacity(source.inputs.len());
    for (i, si) in source.inputs.iter().enumerate() {
        let src = match (&si.context, &si.var) {
            (Some(key), None) => DeciderInputSource::Context(key.clone()),
            (None, Some(name)) => DeciderInputSource::Var(name.clone()),
            (Some(_), Some(_)) | (None, None) => {
                let which = if si.context.is_some() {
                    "names both context and var"
                } else {
                    "names neither context nor var"
                };
                return Err(anyhow!(
                    "validation error: E-DECIDER-INPUT: state {:?} field {:?}: input {} \
                     (label {:?}) {}; each input names exactly one source\n  \
                     remedy: write either `context: <key>` or `var: <NAME>`",
                    state_name,
                    field_name,
                    i + 1,
                    si.label,
                    which
                ));
            }
        };
        inputs.push(DeciderInput {
            source: src,
            label: si.label.clone(),
            max_bytes: si.max_bytes.unwrap_or(DEFAULT_MAX_BYTES),
        });
    }

    Ok(FieldDecider {
        stability,
        answers,
        escape: source.escape.as_ref().map(|e| DeciderEscape {
            value: e.value.clone(),
            description: e.description.clone(),
        }),
        inputs,
    })
}

#[derive(Debug, Deserialize)]
struct SourceGate {
    #[serde(rename = "type")]
    gate_type: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    timeout: u32,
    #[serde(default)]
    key: String,
    #[serde(default)]
    pattern: String,
    #[serde(default)]
    override_default: Option<serde_json::Value>,
    #[serde(default)]
    completion: Option<String>,
    #[serde(default)]
    name_filter: Option<String>,
    /// Kept as a raw YAML value so `compile_gate` can reject anything but a
    /// boolean with an error that names the state and gate.
    #[serde(default)]
    overridable: Option<serde_yaml_ng::Value>,
    /// Request id for `request-leg` gates.
    #[serde(default)]
    request: String,
    /// Leg name for `request-leg` gates.
    #[serde(default)]
    leg: String,
    /// Kept as a raw YAML value so `compile_gate` can reject a malformed
    /// `expect` with an error that names the state and gate.
    #[serde(default)]
    expect: Option<serde_yaml_ng::Value>,
    /// Re-evaluation settings; allowed on `command` gates only.
    #[serde(default)]
    poll: Option<SourcePollSpec>,
    /// A `decider-check` gate's byte budget, kept raw so a malformed value
    /// is refused with `E-DECIDER-CHECK-BUDGET` naming the state and check.
    #[serde(default)]
    max_bytes: Option<serde_yaml_ng::Value>,
    /// A `decider-check` gate's input label, kept raw likewise.
    #[serde(default)]
    label: Option<serde_yaml_ng::Value>,
    /// A `decider-check` gate's criteria: a map from `rule_id` to the
    /// criterion, in declaration order.
    #[serde(default)]
    criteria: Option<serde_yaml_ng::Value>,
    /// A `decider-check` gate's unit mode, kept raw so a value other than
    /// `jsonl` is refused with `E-DECIDER-CHECK-UNITS` naming the check.
    #[serde(default)]
    units: Option<serde_yaml_ng::Value>,
    /// A `decider-check` gate's per-evaluation unit cap, kept raw so a value
    /// that isn't a whole number of at least 1 is refused with
    /// `E-DECIDER-CHECK-UNITS` naming the check.
    #[serde(default)]
    max_units: Option<serde_yaml_ng::Value>,
    /// A `decider-check` gate's unit document and section names, kept raw so
    /// a value that isn't a name-shaped string is refused with
    /// `E-DECIDER-CHECK-UNITS` naming the check.
    #[serde(default)]
    unit_document: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    unit_section: Option<serde_yaml_ng::Value>,
    /// A `command` gate's "not ready" exit codes. The compiled-template
    /// validator checks the gate type and the range.
    #[serde(default)]
    not_ready_exit_codes: Vec<i32>,
    /// Every key the fields above don't name. `SourceState` uses
    /// `deny_unknown_fields`, but serde's error for it surfaces only as the
    /// outer "failed to parse front-matter" context, which names neither the
    /// state nor the gate. Collecting the leftovers lets `compile_gate` refuse
    /// them with an error that does, so a misspelled `overrideable: false`
    /// can't compile and quietly leave the gate overridable.
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_yaml_ng::Value>,
}

/// A gate's `poll:` block in source YAML.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcePollSpec {
    #[serde(default)]
    interval_secs: u32,
    #[serde(default)]
    timeout_secs: u32,
    #[serde(default)]
    hold_secs: u32,
    #[serde(default)]
    pending_exit_code: Option<i32>,
}

/// The keys a gate declaration may carry, listed in unknown-key errors.
const SOURCE_GATE_KEYS: &[&str] = &[
    "type",
    "command",
    "timeout",
    "key",
    "pattern",
    "override_default",
    "completion",
    "name_filter",
    "overridable",
    "request",
    "leg",
    "expect",
    "poll",
    "max_bytes",
    "label",
    "criteria",
    "units",
    "max_units",
    "unit_document",
    "unit_section",
    "not_ready_exit_codes",
];

/// The keys a decider-check criterion may carry.
const SOURCE_CRITERION_KEYS: &[&str] = &[
    "rule_ref",
    "question",
    "pass",
    "fail",
    "escape",
    "threshold",
    "mode",
    "summary",
    "rule_text",
    "stability",
];

/// Compile a YAML/Markdown template source file to a FormatVersion=1 CompiledTemplate.
///
/// `strict` is passed through to `validate()`. When `true`, a state with gates
/// but no `gates.*` when-clause references is a hard error. When `false`, the
/// same condition emits a warning to stderr and compilation continues.
pub fn compile(source_path: &Path, strict: bool) -> anyhow::Result<CompiledTemplate> {
    let content = std::fs::read_to_string(source_path)
        .with_context(|| format!("failed to read template source: {}", source_path.display()))?;

    let (frontmatter_str, body) = split_frontmatter(&content).ok_or_else(|| {
        anyhow!("invalid YAML: template must begin with YAML front-matter delimited by '---'")
    })?;

    // The parse error is part of the message, not only the error chain: the
    // CLI prints the top-level message, and a key misspelled inside a strict
    // block (say `thresold:` in a decider answer, or `valuez:` in a variable
    // declaration) is only named down there.
    refuse_pool_settings_in_states(frontmatter_str)?;
    let fm: SourceFrontmatter = serde_yaml_ng::from_str(frontmatter_str)
        .map_err(|e| anyhow!("invalid YAML: failed to parse front-matter: {}", e))?;

    // Validate required front-matter fields.
    if fm.name.is_empty() {
        return Err(anyhow!("missing required field: name"));
    }
    if fm.version.is_empty() {
        return Err(anyhow!("missing required field: version"));
    }
    if fm.initial_state.is_empty() {
        return Err(anyhow!("missing required field: initial_state"));
    }
    if fm.states.is_empty() {
        return Err(anyhow!("template has no states"));
    }

    // Extract directives from the markdown body for each declared state.
    let directives = extract_directives(&fm.states, body);

    // Build compiled states.
    let mut compiled_states: BTreeMap<String, TemplateState> = BTreeMap::new();
    for (state_name, source_state) in &fm.states {
        let (directive, details) = directives.get(state_name).cloned().unwrap_or_default();
        if directive.is_empty() {
            return Err(anyhow!(
                "state {:?} has no directive section in markdown body",
                state_name
            ));
        }

        let mut compiled_gates: BTreeMap<String, Gate> = BTreeMap::new();
        for (gate_name, source_gate) in &source_state.gates {
            let gate = compile_gate(state_name, gate_name, source_gate)?;
            compiled_gates.insert(gate_name.clone(), gate);
        }
        resolve_unit_caps(state_name, &mut compiled_gates)?;

        // Transform source transitions to compiled transitions.
        let compiled_transitions: Vec<Transition> = source_state
            .transitions
            .iter()
            .map(|st| compile_transition(state_name, st))
            .collect::<anyhow::Result<_>>()?;

        // Transform source accepts to compiled accepts.
        let compiled_accepts: Option<BTreeMap<String, FieldSchema>> =
            if source_state.accepts.is_empty() {
                None
            } else {
                let mut fields = BTreeMap::new();
                for (k, v) in &source_state.accepts {
                    // A question that names a level gets its own key, which
                    // a koto that doesn't know levels never acts on.
                    let (classifier, decider) = v
                        .decider
                        .as_ref()
                        .map(|d| lower_decider(state_name, k, d))
                        .transpose()?
                        .into_iter()
                        .partition::<Vec<_>, _>(|d| d.stability.is_some());
                    fields.insert(
                        k.clone(),
                        FieldSchema {
                            field_type: v.field_type.clone(),
                            required: v.required,
                            values: v.values.clone(),
                            description: v.description.clone(),
                            decider: decider.into_iter().next(),
                            classifier: classifier.into_iter().next(),
                        },
                    );
                }
                Some(fields)
            };

        // Transform source default_action to compiled ActionDecl.
        let timeout_secs = match &source_state.default_action {
            Some(sa) => compile_action_timeout(state_name, &sa.timeout_secs)?,
            None => None,
        };
        let compiled_action = source_state.default_action.as_ref().map(|sa| ActionDecl {
            command: sa.command.clone(),
            working_dir: sa.working_dir.clone(),
            requires_confirmation: sa.requires_confirmation,
            polling: sa.polling.as_ref().map(|sp| PollingConfig {
                interval_secs: sp.interval_secs,
                timeout_secs: sp.timeout_secs,
            }),
            fallback: sa.fallback.clone(),
            capture_stdout_as: sa.capture_stdout_as.clone(),
            capture_allow_empty: sa.capture_allow_empty,
            pool: sa.pool.clone(),
            background: sa.background,
            timeout_secs,
        });

        let compiled_materialize_children =
            source_state
                .materialize_children
                .as_ref()
                .map(|sm| MaterializeChildrenSpec {
                    from_field: sm.from_field.clone(),
                    default_template: sm.default_template.clone(),
                    failure_policy: sm.failure_policy,
                });

        // Transform source skip_if to compiled skip_if (HashMap -> BTreeMap for determinism).
        let compiled_skip_if: Option<std::collections::BTreeMap<String, serde_json::Value>> =
            source_state
                .skip_if
                .as_ref()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());

        if matches!(&source_state.clear_on_entry, Some(keys) if keys.is_empty()) {
            return Err(anyhow!(
                "state {:?}: clear_on_entry must list at least one key\n  \
                 remedy: list the keys to clear, or remove the field",
                state_name
            ));
        }

        let compiled_result = match &source_state.result {
            Some(map) => Some(compile_result_map(state_name, map)?),
            None => None,
        };

        let directive_rules = match &source_state.directive_rules {
            Some(value) => compile_directive_rules(state_name, value)?,
            None => Vec::new(),
        };

        let wait = compile_wait(state_name, source_state.terminal, &source_state.wait)?;
        let title = compile_title(state_name, &source_state.title)?;

        compiled_states.insert(
            state_name.clone(),
            TemplateState {
                directive,
                details,
                transitions: compiled_transitions,
                terminal: source_state.terminal,
                gates: compiled_gates,
                accepts: compiled_accepts,
                integration: source_state.integration.clone(),
                default_action: compiled_action,
                materialize_children: compiled_materialize_children,
                failure: source_state.failure,
                skipped_marker: source_state.skipped_marker,
                skip_if: compiled_skip_if,
                result: compiled_result,
                clear_on_entry: source_state.clear_on_entry.clone().unwrap_or_default(),
                directive_rules,
                wait,
                title,
            },
        );
    }

    // Validate transition targets exist.
    for (state_name, state) in &compiled_states {
        for transition in &state.transitions {
            if !compiled_states.contains_key(&transition.target) {
                return Err(anyhow!(
                    "state {:?} references undefined transition target {:?}",
                    state_name,
                    transition.target
                ));
            }
        }
    }

    // Validate initial_state is declared.
    if !compiled_states.contains_key(&fm.initial_state) {
        return Err(anyhow!(
            "initial_state {:?} is not a declared state",
            fm.initial_state
        ));
    }

    // Build compiled variables, refusing an incoherent constraint.
    let mut variables: BTreeMap<String, VariableDecl> = BTreeMap::new();
    for (k, v) in fm.variables {
        if matches!(&v.values, Some(list) if list.is_empty()) {
            return Err(anyhow!("variable {:?}: values: must not be empty", k));
        }
        if matches!(&v.pattern, Some(p) if p.is_empty()) {
            return Err(anyhow!("variable {:?}: pattern: must not be empty", k));
        }
        let decl = VariableDecl {
            description: v.description,
            required: v.required,
            default: v.default,
            values: v.values.unwrap_or_default(),
            pattern: v.pattern.unwrap_or_default(),
            rebind: v.rebind,
        };
        decl.validate_declaration(&k).map_err(|e| anyhow!(e))?;
        variables.insert(k, decl);
    }

    let template = CompiledTemplate {
        format_version: 1,
        name: fm.name,
        version: fm.version,
        description: fm.description,
        initial_state: fm.initial_state,
        variables,
        states: compiled_states,
        pass_env: fm.pass_env,
        review_vocabulary: fm.review_vocabulary,
    };

    // Run validation rules (includes evidence routing validation).
    template
        .validate(strict)
        .map_err(|e| anyhow!("validation error: {}", e))?;

    // Issue 8: E9 resolution check and F5 (skipped_marker reachability)
    // on batch-eligible child templates. Both need the source path to
    // resolve relative `default_template` references against the parent
    // template's directory, so they live here rather than in `validate`.
    validate_default_template_references(&template, source_path)?;

    Ok(template)
}

/// Convert a source `result:` map to its compiled form.
///
/// A value must be a scalar. Strings are taken as written; a number or a
/// boolean is a literal and is taken in its YAML text form, so `pr: 12`
/// and `pr: "12"` compile alike. A mapping, a sequence, or an empty value
/// fails, because a result is a flat map of strings that a reader routes
/// on without knowing the template. The rest of the grammar is checked in
/// [`crate::template::result_map::validate_result_map`] during `validate`.
fn compile_result_map(
    state_name: &str,
    source: &BTreeMap<String, serde_yaml_ng::Value>,
) -> anyhow::Result<BTreeMap<String, String>> {
    use serde_yaml_ng::Value;
    let mut out = BTreeMap::new();
    for (key, value) in source {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            other => {
                let kind = match other {
                    Value::Mapping(_) => "a mapping",
                    Value::Sequence(_) => "a sequence",
                    Value::Null => "empty",
                    _ => "not a string",
                };
                return Err(anyhow!(
                    "state {:?}: result key {:?} is {}; a result value must be a string\n  \
                     remedy: write the value as a string holding literal text, {{{{VAR}}}}, \
                     or ${{context.<key>}}",
                    state_name,
                    key,
                    kind
                ));
            }
        };
        out.insert(key.clone(), text);
    }
    Ok(out)
}

/// E9 resolution + F5 warning.
///
/// For every state with a `materialize_children` hook, resolve the hook's
/// `default_template` against the compiling template's directory. The path
/// must point to a file that itself compiles without error; any failure is
/// surfaced as an E9 error naming the declaring state.
///
/// When the child template compiles, fire warning F5 on stderr if the
/// child lacks a terminal state with `skipped_marker: true` that is
/// reachable from its initial state. The check is intentionally permissive
/// about "scheduler-writable transitions" (Decision 9): for now any
/// transition counts as reachable. F5 is a warning, not an error, because
/// batch-eligibility is not knowable when a child template is compiled in
/// isolation.
///
/// Warnings are printed to stderr via `eprintln!` in the same style as
/// D4/D5 and W1-W5.
fn validate_default_template_references(
    template: &CompiledTemplate,
    source_path: &Path,
) -> anyhow::Result<()> {
    // Resolve the parent template's directory. Relative default_template
    // paths anchor here. `canonicalize` may fail if the source path is a
    // temporary with a stripped parent; fall back to the raw parent.
    let source_dir = source_path
        .canonicalize()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()))
        .or_else(|| source_path.parent().map(|p| p.to_path_buf()));

    for (state_name, state) in &template.states {
        let hook = match &state.materialize_children {
            Some(h) => h,
            None => continue,
        };
        // E1 already caught empty from_field; E9's non-emptiness is
        // checked in validate(). Skip empty here defensively.
        if hook.default_template.is_empty() {
            continue;
        }

        // Resolve default_template against source_dir. Absolute paths
        // pass through unchanged.
        let candidate = std::path::Path::new(&hook.default_template);
        let resolved: std::path::PathBuf = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else if let Some(dir) = &source_dir {
            dir.join(candidate)
        } else {
            candidate.to_path_buf()
        };

        // Guard against infinite recursion: a template that names itself
        // as its own default_template would loop. Compare canonical paths
        // when possible, raw otherwise.
        let same_as_source = match (resolved.canonicalize(), source_path.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => resolved == source_path,
        };
        if same_as_source {
            return Err(anyhow!(
                "E9: state {:?}: default_template {:?} resolves to the parent template itself; \
                 child templates must be distinct files\n  \
                 remedy: point default_template at a separate child template file",
                state_name,
                hook.default_template
            ));
        }

        // Compile the child. Any error is wrapped as E9.
        let child = compile(&resolved, true).map_err(|e| {
            anyhow!(
                "E9: state {:?}: default_template {:?} (resolved to {}) did not compile: {}\n  \
                 remedy: fix the child template so it compiles, or point default_template at a valid template file",
                state_name,
                hook.default_template,
                resolved.display(),
                e
            )
        })?;

        // F5 warning: child lacks a reachable skipped_marker terminal.
        if !child_has_reachable_skipped_marker(&child) {
            eprintln!(
                "warning: F5: child template {:?} (referenced by state {:?} default_template {:?}) \
                 has no reachable terminal state with `skipped_marker: true`; \
                 the batch scheduler will not be able to materialize skip markers for this template\n  \
                 remedy: add a terminal state with `skipped_marker: true` reachable from the initial state",
                child.name,
                state_name,
                hook.default_template
            );
        }
    }
    Ok(())
}

/// F5 helper: walk transitions from `initial_state` and return true if any
/// reachable state is terminal with `skipped_marker: true`.
///
/// Decision 9 distinguishes scheduler-writable transitions from
/// agent-submitted ones, but we conservatively treat every transition as
/// reachable here. Narrowing to scheduler-writable transitions lands in a
/// later phase once the transition metadata is finalized.
// TODO(issue-8/F5): narrow reachability to scheduler-writable transitions
// once Decision 9's metadata is exposed on `Transition`.
fn child_has_reachable_skipped_marker(child: &CompiledTemplate) -> bool {
    let mut visited: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut frontier: Vec<&str> = Vec::new();
    if child.states.contains_key(child.initial_state.as_str()) {
        frontier.push(child.initial_state.as_str());
    }
    while let Some(name) = frontier.pop() {
        if !visited.insert(name) {
            continue;
        }
        let state = match child.states.get(name) {
            Some(s) => s,
            None => continue,
        };
        if state.terminal && state.skipped_marker {
            return true;
        }
        for transition in &state.transitions {
            if !visited.contains(transition.target.as_str()) {
                frontier.push(transition.target.as_str());
            }
        }
    }
    false
}

fn compile_gate(state_name: &str, gate_name: &str, source: &SourceGate) -> anyhow::Result<Gate> {
    if let Some(unknown_key) = source.unknown.keys().next() {
        return Err(anyhow!(
            "state {:?} gate {:?}: unknown key {:?}; a gate accepts only: {}",
            state_name,
            gate_name,
            unknown_key,
            SOURCE_GATE_KEYS.join(", ")
        ));
    }
    let overridable = match &source.overridable {
        None => true,
        Some(serde_yaml_ng::Value::Bool(b)) => *b,
        Some(other) => {
            return Err(anyhow!(
                "state {:?} gate {:?}: overridable must be a boolean (true or false), found {}",
                state_name,
                gate_name,
                serde_json::to_string(other).unwrap_or_else(|_| format!("{:?}", other))
            ));
        }
    };
    if !overridable && source.override_default.is_some() {
        return Err(anyhow!(
            "state {:?} gate {:?}: override_default is declared on a gate with overridable: false; \
             no override can ever apply it. Remove override_default, or make the gate overridable",
            state_name,
            gate_name
        ));
    }
    if !source.not_ready_exit_codes.is_empty() && source.gate_type != GATE_TYPE_COMMAND {
        return Err(anyhow!(
            "state {:?} gate {:?}: not_ready_exit_codes is only allowed on a command gate, not on {:?}",
            state_name,
            gate_name,
            source.gate_type
        ));
    }
    if source.gate_type == GATE_TYPE_DECIDER_CHECK {
        return compile_decider_check(state_name, gate_name, source, overridable);
    }
    for (key, present) in [
        ("max_bytes", source.max_bytes.is_some()),
        ("label", source.label.is_some()),
        ("criteria", source.criteria.is_some()),
        ("units", source.units.is_some()),
        ("max_units", source.max_units.is_some()),
        ("unit_document", source.unit_document.is_some()),
        ("unit_section", source.unit_section.is_some()),
    ] {
        if present {
            return Err(anyhow!(
                "validation error: E-DECIDER-CHECK-FIELD: state {:?} gate {:?}: {} is only \
                 allowed on a decider-check gate, not on {:?}\n  \
                 remedy: remove {}, or make the gate type decider-check",
                state_name,
                gate_name,
                key,
                source.gate_type,
                key
            ));
        }
    }
    if source.poll.is_some() && source.gate_type != GATE_TYPE_COMMAND {
        return Err(anyhow!(
            "state {:?} gate {:?}: poll is only allowed on a command gate, not on {:?}",
            state_name,
            gate_name,
            source.gate_type
        ));
    }
    match source.gate_type.as_str() {
        GATE_TYPE_COMMAND => {
            if source.command.is_empty() {
                return Err(anyhow!(
                    "state {:?} gate {:?}: command must not be empty",
                    state_name,
                    gate_name
                ));
            }
            Ok(Gate {
                gate_type: source.gate_type.clone(),
                command: source.command.clone(),
                timeout: source.timeout,
                key: String::new(),
                pattern: String::new(),
                override_default: source.override_default.clone(),
                completion: None,
                name_filter: None,
                overridable,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: source.poll.as_ref().map(|p| PollSpec {
                    interval_secs: p.interval_secs,
                    timeout_secs: p.timeout_secs,
                    hold_secs: p.hold_secs,
                    pending_exit_code: p.pending_exit_code.unwrap_or(DEFAULT_PENDING_EXIT_CODE),
                }),
                decider_check: None,
                not_ready_exit_codes: source.not_ready_exit_codes.clone(),
            })
        }
        GATE_TYPE_CONTEXT_EXISTS => {
            if source.key.is_empty() {
                return Err(anyhow!(
                    "state {:?} gate {:?}: context-exists gate must have a non-empty key",
                    state_name,
                    gate_name
                ));
            }
            Ok(Gate {
                gate_type: source.gate_type.clone(),
                command: String::new(),
                timeout: 0,
                key: source.key.clone(),
                pattern: String::new(),
                override_default: source.override_default.clone(),
                completion: None,
                name_filter: None,
                overridable,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            })
        }
        GATE_TYPE_CONTEXT_MATCHES => {
            if source.key.is_empty() {
                return Err(anyhow!(
                    "state {:?} gate {:?}: context-matches gate must have a non-empty key",
                    state_name,
                    gate_name
                ));
            }
            if source.pattern.is_empty() {
                return Err(anyhow!(
                    "state {:?} gate {:?}: context-matches gate must have a non-empty pattern",
                    state_name,
                    gate_name
                ));
            }
            Ok(Gate {
                gate_type: source.gate_type.clone(),
                command: String::new(),
                timeout: 0,
                key: source.key.clone(),
                pattern: source.pattern.clone(),
                override_default: source.override_default.clone(),
                completion: None,
                name_filter: None,
                overridable,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            })
        }
        GATE_TYPE_CHILDREN_COMPLETE => {
            // Validate completion prefix.
            if let Some(ref completion) = source.completion {
                if completion != "terminal"
                    && !completion.starts_with("state:")
                    && !completion.starts_with("context:")
                {
                    return Err(anyhow!(
                        "state {:?} gate {:?}: unknown completion prefix {:?}; \
                         only \"terminal\" is supported (\"state:*\" and \"context:*\" are reserved)",
                        state_name,
                        gate_name,
                        completion
                    ));
                }
                if completion.starts_with("state:") || completion.starts_with("context:") {
                    return Err(anyhow!(
                        "state {:?} gate {:?}: completion mode {:?} is reserved but not yet implemented",
                        state_name,
                        gate_name,
                        completion
                    ));
                }
            }
            Ok(Gate {
                gate_type: source.gate_type.clone(),
                command: String::new(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: source.override_default.clone(),
                completion: source.completion.clone(),
                name_filter: source.name_filter.clone(),
                overridable,
                request: String::new(),
                leg: String::new(),
                expect: None,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            })
        }
        GATE_TYPE_REQUEST_LEG => {
            let expect = match &source.expect {
                None => None,
                Some(raw) => Some(compile_expect(state_name, gate_name, raw)?),
            };
            let gate = Gate {
                gate_type: source.gate_type.clone(),
                command: String::new(),
                timeout: 0,
                key: String::new(),
                pattern: String::new(),
                override_default: source.override_default.clone(),
                completion: None,
                name_filter: None,
                overridable,
                request: source.request.clone(),
                leg: source.leg.clone(),
                expect,
                poll: None,
                decider_check: None,
                not_ready_exit_codes: Vec::new(),
            };
            super::types::validate_request_leg_gate(state_name, gate_name, &gate)
                .map_err(|e| anyhow!(e))?;
            Ok(gate)
        }
        other => Err(anyhow!(
            "state {:?} gate {:?}: unsupported gate type {:?}; supported types: {}. \
             Field-based gates (field_not_empty, field_equals) have been replaced by accepts/when. \
             Use accepts blocks for evidence schema and when conditions for routing.",
            state_name,
            gate_name,
            other,
            SUPPORTED_GATE_TYPES.join(", ")
        )),
    }
}

/// The keys a `directive_rules` entry takes, every one required.
const DIRECTIVE_RULE_KEYS: [&str; 4] = ["rule_id", "check", "extent", "when_set"];

/// Lower a state's `directive_rules` from its YAML value.
///
/// Only the shape is checked here: a list of maps, each with exactly the four
/// keys as strings, and an `extent` of `summary` or `full` (the case matters,
/// as it does for every closed set a template names). The bounds on
/// `rule_id` and `check`, and what `when_set` may name, are checked by
/// `CompiledTemplate::validate`, so a cached template is held to them too.
fn compile_directive_rules(
    state_name: &str,
    value: &serde_yaml_ng::Value,
) -> anyhow::Result<Vec<super::types::DirectiveRule>> {
    use super::decider_check::RuleLevel;
    use serde_yaml_ng::Value;
    let err = |code: &str, detail: String, remedy: &str| {
        anyhow!(
            "validation error: {}: state {:?}: directive_rules{}\n  remedy: {}",
            code,
            state_name,
            detail,
            remedy
        )
    };
    let Value::Sequence(entries) = value else {
        return Err(err(
            "E-DIRECTIVE-RULE-SHAPE",
            " must be a list of entries".into(),
            "write directive_rules as a list, one entry per rule",
        ));
    };
    // An empty list compiles to the same JSON as no field, so it is refused
    // like `clear_on_entry: []`: written out, it most likely means rules
    // were meant to be listed and weren't.
    if entries.is_empty() {
        return Err(err(
            "E-DIRECTIVE-RULE-SHAPE",
            " must list at least one entry".into(),
            "list the rules the directive carries, or remove the field",
        ));
    }
    let mut rules = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let Value::Mapping(map) = entry else {
            return Err(err(
                "E-DIRECTIVE-RULE-SHAPE",
                format!(" entry {} must be a map", i),
                "give each entry rule_id, check, extent and when_set",
            ));
        };
        let mut fields: BTreeMap<&str, String> = BTreeMap::new();
        for (k, v) in map {
            let key = match k.as_str() {
                Some(key) if DIRECTIVE_RULE_KEYS.contains(&key) => key,
                _ => {
                    return Err(err(
                        "E-DIRECTIVE-RULE-SHAPE",
                        format!(
                            " entry {}: unknown key {:?}; an entry takes rule_id, check, \
                             extent and when_set",
                            i,
                            k.as_str().unwrap_or("<not a string>")
                        ),
                        "remove the key",
                    ))
                }
            };
            let Some(text) = v.as_str() else {
                return Err(err(
                    "E-DIRECTIVE-RULE-SHAPE",
                    format!(" entry {}: {} must be a string", i, key),
                    "write the value as a string",
                ));
            };
            fields.insert(key, text.to_string());
        }
        for key in DIRECTIVE_RULE_KEYS {
            if !fields.contains_key(key) {
                return Err(err(
                    "E-DIRECTIVE-RULE-MISSING",
                    format!(" entry {}: missing {}", i, key),
                    "give each entry rule_id, check, extent and when_set",
                ));
            }
        }
        let extent = match fields["extent"].as_str() {
            "summary" => RuleLevel::Summary,
            "full" => RuleLevel::Full,
            other => {
                return Err(err(
                    "E-DIRECTIVE-RULE-EXTENT",
                    format!(" entry {}: extent {:?} is not summary or full", i, other),
                    "set extent to summary or full",
                ))
            }
        };
        rules.push(super::types::DirectiveRule {
            rule_id: fields["rule_id"].clone(),
            check: fields["check"].clone(),
            extent,
            when_set: fields["when_set"].clone(),
        });
    }
    Ok(rules)
}

/// Compile a `decider-check` gate (DESIGN-koto-decider-checks.md, Decision
/// 1), resolving every default.
///
/// What the compiled types can't represent fails only here: a key a gate or
/// criterion doesn't take, a value of the wrong type, and an unknown mode.
/// `poll`, `overridable: false` and an empty command are refused here for
/// the source-level message and again in `CompiledTemplate::validate` for a
/// cached template. Bounds and required text are checked on the compiled
/// form by [`validate_spec`](super::decider_check::validate_spec) through
/// `CompiledTemplate::validate` alone.
fn compile_decider_check(
    state_name: &str,
    gate_name: &str,
    source: &SourceGate,
    overridable: bool,
) -> anyhow::Result<Gate> {
    use super::decider_check::{
        CheckCriterion, CheckMode, DeciderCheckSpec, UnitsMode, DEFAULT_CHECK_LABEL,
        DEFAULT_CHECK_MAX_BYTES, DEFAULT_CHECK_THRESHOLD,
    };
    let err = |code: &str, detail: String, remedy: &str| {
        anyhow!(
            "validation error: {}: state {:?} check {:?}{}\n  remedy: {}",
            code,
            state_name,
            gate_name,
            detail,
            remedy
        )
    };
    if source.poll.is_some() {
        return Err(err(
            "E-DECIDER-CHECK-POLL",
            ": poll is not allowed on a decider check; each evaluation asks the decider".into(),
            "remove poll",
        ));
    }
    if !overridable {
        return Err(err(
            "E-DECIDER-CHECK-OVERRIDABLE",
            ": a decider check can't be overridable: false; a check that can be wrong must \
             always have a way past"
                .into(),
            "remove overridable: false",
        ));
    }
    if source.command.trim().is_empty() {
        return Err(err(
            "E-DECIDER-CHECK-FIELD",
            ": command must not be empty; its output is the slice the criteria judge".into(),
            "set command to the extraction command",
        ));
    }
    for (key, present) in [
        ("key", !source.key.is_empty()),
        ("pattern", !source.pattern.is_empty()),
        ("completion", source.completion.is_some()),
        ("name_filter", source.name_filter.is_some()),
        ("request", !source.request.is_empty()),
        ("leg", !source.leg.is_empty()),
        ("expect", source.expect.is_some()),
    ] {
        if present {
            return Err(err(
                "E-DECIDER-CHECK-FIELD",
                format!(": {} is not a decider-check key", key),
                "remove it",
            ));
        }
    }
    let max_bytes = match &source.max_bytes {
        None => DEFAULT_CHECK_MAX_BYTES,
        Some(v) => match v.as_u64() {
            Some(n) if n <= u64::from(u32::MAX) => n as u32,
            _ => {
                return Err(err(
                    "E-DECIDER-CHECK-BUDGET",
                    format!(": max_bytes must be a whole number of bytes, found {:?}", v),
                    "set max_bytes from 1 to 8192, or omit it",
                ))
            }
        },
    };
    let label = match &source.label {
        None => DEFAULT_CHECK_LABEL.to_string(),
        Some(serde_yaml_ng::Value::String(l)) => l.clone(),
        Some(v) => {
            return Err(err(
                "E-DECIDER-CHECK-LABEL",
                format!(": label must be a string, found {:?}", v),
                "set label to a short name such as comments",
            ))
        }
    };
    let units = match &source.units {
        None => None,
        Some(v) => match v.as_str().and_then(UnitsMode::parse) {
            Some(mode) => Some(mode),
            None => {
                return Err(err(
                    "E-DECIDER-CHECK-UNITS",
                    format!(
                        ": units must be one of {}, found {:?}",
                        UnitsMode::NAMES.join(", "),
                        v
                    ),
                    "set units to jsonl, or omit it to grade the whole output as one slice",
                ))
            }
        },
    };
    let max_units = match &source.max_units {
        None => None,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=u64::from(u32::MAX)).contains(&n) => Some(n as u32),
            _ => {
                return Err(err(
                    "E-DECIDER-CHECK-UNITS",
                    format!(
                        ": max_units must be a whole number of units, at least 1, found {:?}",
                        v
                    ),
                    "set max_units to the most units one evaluation grades, or omit it",
                ))
            }
        },
    };
    // The name shape and the unit-mode rule are `validate_spec`'s, so a
    // cached template gets them too; only the type is checked here.
    let unit_label = |key: &str, raw: &Option<serde_yaml_ng::Value>| match raw {
        None => Ok(None),
        Some(serde_yaml_ng::Value::String(s)) => Ok(Some(s.clone())),
        Some(v) => Err(err(
            "E-DECIDER-CHECK-UNITS",
            format!(": {} must be a string, found {:?}", key, v),
            "set it to a short name such as prd, or omit it",
        )),
    };
    let unit_document = unit_label("unit_document", &source.unit_document)?;
    let unit_section = unit_label("unit_section", &source.unit_section)?;
    let mut criteria = Vec::new();
    // Those that name a level.
    let mut levelled = Vec::new();
    match &source.criteria {
        None => {}
        Some(serde_yaml_ng::Value::Mapping(map)) => {
            for (key, value) in map {
                let rule_id = match key {
                    serde_yaml_ng::Value::String(k) => k.clone(),
                    other => {
                        return Err(err(
                            "E-DECIDER-CHECK-FIELD",
                            format!(": criterion key {:?} must be a string rule_id", other),
                            "key each criterion by its rule_id",
                        ))
                    }
                };
                let at = format!(" criterion {:?}", rule_id);
                let serde_yaml_ng::Value::Mapping(fields) = value else {
                    return Err(err(
                        "E-DECIDER-CHECK-FIELD",
                        format!("{}: a criterion must be a map of its fields", at),
                        "write rule_ref, question, pass, fail and escape under the criterion",
                    ));
                };
                for k in fields.keys() {
                    let known = k
                        .as_str()
                        .is_some_and(|k| SOURCE_CRITERION_KEYS.contains(&k));
                    if !known {
                        return Err(err(
                            "E-DECIDER-CHECK-FIELD",
                            format!(
                                "{}: unknown key {:?}; a criterion accepts only: {}",
                                at,
                                k,
                                SOURCE_CRITERION_KEYS.join(", ")
                            ),
                            "remove or correct the key",
                        ));
                    }
                }
                let text = |name: &str| -> anyhow::Result<String> {
                    match fields.get(name) {
                        None => Ok(String::new()),
                        Some(serde_yaml_ng::Value::String(t)) => Ok(t.clone()),
                        Some(v) => Err(err(
                            "E-DECIDER-CHECK-FIELD",
                            format!("{}: {} must be a string, found {:?}", at, name, v),
                            "quote the text",
                        )),
                    }
                };
                let rule_ref = text("rule_ref")?;
                let question = text("question")?;
                let pass = text("pass")?;
                let fail = text("fail")?;
                let escape = text("escape")?;
                // Absent stays absent; a present but empty text is
                // refused by `validate_spec` with E-DECIDER-CHECK-RULE.
                let summary = match fields.get("summary") {
                    None => None,
                    Some(_) => Some(text("summary")?),
                };
                let rule_text = match fields.get("rule_text") {
                    None => None,
                    Some(_) => Some(text("rule_text")?),
                };
                let threshold = match fields.get("threshold") {
                    None => DEFAULT_CHECK_THRESHOLD,
                    Some(v) => v.as_f64().ok_or_else(|| {
                        err(
                            "E-DECIDER-CHECK-THRESHOLD",
                            format!("{}: threshold must be a number, found {:?}", at, v),
                            "set a threshold from 0.5 to 1.0, or omit it for 0.9",
                        )
                    })?,
                };
                let mode = match fields.get("mode") {
                    None => CheckMode::DEFAULT,
                    Some(serde_yaml_ng::Value::String(m)) => {
                        CheckMode::parse(m).ok_or_else(|| {
                            err(
                                "E-DECIDER-CHECK-MODE",
                                format!(
                                    "{}: unknown mode {:?}; a mode is one of {}",
                                    at,
                                    m,
                                    CheckMode::NAMES.join(", ")
                                ),
                                "use shadow or veto, or omit mode for shadow",
                            )
                        })?
                    }
                    Some(v) => {
                        return Err(err(
                            "E-DECIDER-CHECK-MODE",
                            format!("{}: mode must be shadow or veto, found {:?}", at, v),
                            "use shadow or veto, or omit mode for shadow",
                        ))
                    }
                };
                let stability = fields
                    .get("stability")
                    .map(|v| {
                        let at = format!("state {:?} check {:?}{}", state_name, gate_name, at);
                        parse_stability(&at, v)
                    })
                    .transpose()?;
                if stability.is_some() && fields.contains_key("mode") {
                    return Err(err(
                        "E-CLASSIFIER-STABILITY",
                        format!(
                            "{}: mode {} beside a stability; the level decides whether a fail \
                             blocks",
                            at,
                            mode.as_str()
                        ),
                        "remove the mode; stable lets a fail block and experimental doesn't",
                    ));
                }
                let place = if stability.is_some() {
                    &mut levelled
                } else {
                    &mut criteria
                };
                place.push(CheckCriterion {
                    rule_id,
                    rule_ref,
                    question,
                    pass,
                    fail,
                    escape,
                    threshold,
                    mode: stability.is_none().then_some(mode),
                    summary,
                    rule_text,
                    stability,
                });
            }
        }
        Some(v) => {
            return Err(err(
                "E-DECIDER-CHECK-FIELD",
                format!(
                    ": criteria must be a map from rule_id to criterion, found {:?}",
                    v
                ),
                "key each criterion by its rule_id",
            ))
        }
    }
    Ok(Gate {
        gate_type: source.gate_type.clone(),
        command: source.command.clone(),
        timeout: source.timeout,
        key: String::new(),
        pattern: String::new(),
        override_default: source.override_default.clone(),
        completion: None,
        name_filter: None,
        overridable,
        request: String::new(),
        leg: String::new(),
        expect: None,
        poll: None,
        decider_check: Some(DeciderCheckSpec {
            max_bytes,
            label,
            criteria,
            units,
            max_units,
            unit_document,
            unit_section,
            levelled,
        }),
        not_ready_exit_codes: Vec::new(),
    })
}

/// Write each unit-mode check on one state that declares no `max_units`
/// its share of the state's unit bound (`unit_caps`), so the compiled spec
/// carries the cap the evaluator applies. Refused with
/// `E-DECIDER-CHECK-UNITS` when the declared caps leave no share.
fn resolve_unit_caps(state_name: &str, gates: &mut BTreeMap<String, Gate>) -> anyhow::Result<()> {
    use super::decider_check::{unit_caps, DeciderCheckSpec};
    let checks: Vec<(&str, &DeciderCheckSpec)> = gates
        .iter()
        .filter(|(_, g)| g.gate_type == GATE_TYPE_DECIDER_CHECK)
        .filter_map(|(n, g)| g.decider_check.as_ref().map(|s| (n.as_str(), s)))
        .collect();
    if checks.is_empty() {
        return Ok(());
    }
    let caps = unit_caps(state_name, &checks).map_err(|e| anyhow!("validation error: {}", e))?;
    let names: Vec<String> = checks.iter().map(|(n, _)| n.to_string()).collect();
    for (name, cap) in names.iter().zip(caps) {
        if let Some(spec) = gates.get_mut(name).and_then(|g| g.decider_check.as_mut()) {
            if spec.units.is_some() {
                spec.max_units = cap;
            }
        }
    }
    Ok(())
}

/// Convert a `request-leg` gate's raw `expect` value into its compiled form.
///
/// The shape is a map from payload key to a list of scalar values. Anything
/// else is refused here, naming the state and gate; emptiness and scalar
/// checks on the converted map run in `validate_request_leg_gate`, which the
/// compiled-template validator shares.
fn compile_expect(
    state_name: &str,
    gate_name: &str,
    raw: &serde_yaml_ng::Value,
) -> anyhow::Result<BTreeMap<String, Vec<serde_json::Value>>> {
    let serde_yaml_ng::Value::Mapping(map) = raw else {
        return Err(anyhow!(
            "state {:?} gate {:?}: expect must be a map from payload key to a list of values",
            state_name,
            gate_name
        ));
    };
    let mut out = BTreeMap::new();
    for (key, values) in map {
        let Some(key) = key.as_str() else {
            return Err(anyhow!(
                "state {:?} gate {:?}: expect keys must be strings naming payload keys",
                state_name,
                gate_name
            ));
        };
        let serde_yaml_ng::Value::Sequence(list) = values else {
            return Err(anyhow!(
                "state {:?} gate {:?}: expect key {:?} must map to a list of values, such as [a, b]",
                state_name,
                gate_name,
                key
            ));
        };
        let mut converted = Vec::with_capacity(list.len());
        for value in list {
            let json = serde_json::to_value(value).map_err(|e| {
                anyhow!(
                    "state {:?} gate {:?}: expect key {:?} has a value that is not valid JSON: {}",
                    state_name,
                    gate_name,
                    key,
                    e
                )
            })?;
            converted.push(json);
        }
        out.insert(key.to_string(), converted);
    }
    Ok(out)
}

/// Split a markdown file into front-matter and body.
/// Returns (frontmatter_str, body_str) if the file starts with `---`.
pub(crate) fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let content = content.trim_start_matches('\n');
    if !content.starts_with("---") {
        return None;
    }
    // Find the closing `---` delimiter.
    let after_open = &content[3..];
    // Skip a newline immediately after the opening `---`.
    let after_open = after_open.trim_start_matches('\n');
    // Find the closing delimiter.
    let close_pos = find_frontmatter_close(after_open)?;
    let frontmatter = &after_open[..close_pos];
    let rest = &after_open[close_pos..];
    // Skip past the closing `---` line.
    let body_start = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
    Some((frontmatter, &rest[body_start..]))
}

fn find_frontmatter_close(s: &str) -> Option<usize> {
    let mut pos = 0;
    for line in s.lines() {
        if line.trim() == "---" {
            return Some(pos);
        }
        pos += line.len() + 1; // +1 for the newline
    }
    None
}

/// The `<!-- details -->` marker used to split directive from details content.
const DETAILS_MARKER: &str = "<!-- details -->";

/// Extract directive and details content for each declared state from the
/// markdown body.
///
/// States are identified by `## <state-name>` headings. Content between two
/// consecutive state headings belongs to the first. The declared state list
/// from the front-matter is the authority — headings that don't match a
/// declared state name are treated as directive content, not state boundaries.
///
/// Within each state's content, if a `<!-- details -->` line is found, the
/// content before it becomes the directive and the content after becomes the
/// details. Only the first occurrence of the marker is used. If no marker is
/// present, the entire content is the directive and details is empty.
fn extract_directives(
    states: &HashMap<String, SourceState>,
    body: &str,
) -> HashMap<String, (String, String)> {
    let state_names: std::collections::HashSet<&str> = states.keys().map(|s| s.as_str()).collect();

    let mut directives: HashMap<String, (String, String)> = HashMap::new();
    let mut current_state: Option<&str> = None;
    let mut current_lines: Vec<&str> = Vec::new();

    for line in body.lines() {
        if let Some(heading) = parse_h2_heading(line) {
            if state_names.contains(heading) {
                // Save the previous state's directive.
                if let Some(state) = current_state {
                    directives.insert(state.to_string(), split_directive_details(&current_lines));
                }
                current_state = Some(heading);
                current_lines.clear();
            } else {
                // Not a state boundary — treat as content.
                current_lines.push(line);
            }
        } else {
            current_lines.push(line);
        }
    }

    // Save the last state's directive.
    if let Some(state) = current_state {
        directives.insert(state.to_string(), split_directive_details(&current_lines));
    }

    directives
}

/// Split collected lines into (directive, details) at the first `<!-- details -->` marker.
fn split_directive_details(lines: &[&str]) -> (String, String) {
    let marker_pos = lines.iter().position(|line| line.trim() == DETAILS_MARKER);

    match marker_pos {
        Some(pos) => {
            let directive = lines[..pos].join("\n").trim().to_string();
            let details = lines[pos + 1..].join("\n").trim().to_string();
            (directive, details)
        }
        None => {
            let directive = lines.join("\n").trim().to_string();
            (directive, String::new())
        }
    }
}

/// If the line is a `## heading`, return the heading text.
fn parse_h2_heading(line: &str) -> Option<&str> {
    let line = line.trim_end();
    line.strip_prefix("## ").map(|s| s.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    fn write_temp(content: &str) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content.as_bytes()).unwrap();
        f
    }

    // -----------------------------------------------------------------------
    // background: true off Linux and macOS (PRD-host-resource-pools.md R27)
    // -----------------------------------------------------------------------

    mod background_platform {
        use super::*;
        use crate::pool::platform::force_for_test;

        const SOURCE: &str = "---\nname: t\nversion: \"1\"\ninitial_state: a\n\
            states:\n  a:\n    default_action:\n      command: \"true\"\n\
            ACTION\
            \x20   transitions:\n      - target: b\n  b:\n    terminal: true\n---\n\n\
            ## a\n\nRun.\n\n## b\n\nDone.\n";

        fn compile_action(extra: &str) -> anyhow::Result<CompiledTemplate> {
            let f = write_temp(&SOURCE.replace("ACTION", extra));
            compile(f.path(), true)
        }

        const BACKGROUND: &str = "      background: true\n      timeout_secs: 60\n";

        #[test]
        fn an_unsupported_platform_refuses_background_naming_the_state() {
            let _forced = force_for_test(false);
            let err = compile_action(BACKGROUND).unwrap_err().to_string();
            assert!(err.contains("\"a\""), "names the state: {err}");
            assert!(err.contains("background"), "names the field: {err}");
            assert!(err.contains("Linux and macOS"), "says why: {err}");
        }

        #[test]
        fn an_unsupported_platform_still_compiles_a_pooled_ordinary_action() {
            let _forced = force_for_test(false);
            compile_action("      pool: test-suite\n").unwrap();
        }

        #[test]
        fn a_supported_platform_compiles_background() {
            let _forced = force_for_test(true);
            compile_action(BACKGROUND).unwrap();
        }

        #[test]
        fn linux_and_macos_compile_background_unforced() {
            if cfg!(any(target_os = "linux", target_os = "macos")) {
                compile_action(BACKGROUND).unwrap();
            }
        }
    }

    // -----------------------------------------------------------------------
    // pass_env: (DESIGN-koto-fixed-environment.md)
    // -----------------------------------------------------------------------

    mod pass_env {
        use super::*;
        use crate::template::types::PassEnvWarnings;

        const BASE: &str = "---\nname: t\nversion: \"1\"\ninitial_state: a\n\
            PASS_ENV\
            states:\n  a:\n    terminal: true\n---\n\n## a\n\nDone.\n";

        fn source(pass_env: &str) -> String {
            BASE.replace("PASS_ENV", pass_env)
        }

        #[test]
        fn declared_names_compile_into_the_template() {
            let f = write_temp(&source("pass_env: [GH_DB, EVAL_SCENARIO]\n"));
            let t = compile(f.path(), true).unwrap();
            assert_eq!(t.pass_env, vec!["GH_DB", "EVAL_SCENARIO"]);
        }

        #[test]
        fn a_template_without_declarations_compiles_to_the_same_json() {
            let f = write_temp(&source(""));
            let t = compile(f.path(), true).unwrap();
            let json = serde_json::to_value(&t).unwrap();
            assert!(
                json.get("pass_env").is_none(),
                "no key, so the hash is unchanged"
            );
        }

        #[test]
        fn refused_and_malformed_names_are_errors() {
            for bad in [
                "BASH_ENV",
                "ENV",
                "BASH_FUNC_x",
                "GIT_CONFIG_COUNT",
                "GIT_SSH_COMMAND",
                "GIT_ASKPASS",
                "GH_CONFIG_DIR",
                "\"1BAD\"",
                "\"A-B\"",
            ] {
                let f = write_temp(&source(&format!("pass_env: [{bad}]\n")));
                let err = compile(f.path(), true).unwrap_err().to_string();
                assert!(err.contains("pass_env"), "{bad}: {err}");
            }
        }

        #[test]
        fn a_koto_supplied_name_warns() {
            let f = write_temp(&source("pass_env: [PATH, KOTO_TICK_SESSION, GH_DB]\n"));
            let t = compile(f.path(), true).unwrap();
            let warnings = t.collect_pass_env_warnings();
            assert_eq!(warnings.len(), 2, "{warnings:?}");
            assert!(warnings.iter().all(|w| w.starts_with("W7:")));
        }
    }

    // -----------------------------------------------------------------------
    // review_vocabulary: (`koto review record`)
    // -----------------------------------------------------------------------

    mod review_vocabulary {
        use super::*;

        const BASE: &str = "---\nname: t\nversion: \"1\"\ninitial_state: a\n\
            VOCAB\
            states:\n  a:\n    terminal: true\n---\n\n## a\n\nDone.\n";

        fn source(vocab: &str) -> String {
            BASE.replace("VOCAB", vocab)
        }

        #[test]
        fn declared_seats_and_sections_compile_into_the_template() {
            let f = write_temp(&source(
                "review_vocabulary:\n  seats: [clarity, scope]\n  sections: [goals, frontmatter]\n",
            ));
            let t = compile(f.path(), true).unwrap();
            assert_eq!(t.review_vocabulary.seats, vec!["clarity", "scope"]);
            assert_eq!(t.review_vocabulary.sections, vec!["goals", "frontmatter"]);
            let json = serde_json::to_value(&t).unwrap();
            assert_eq!(
                json["review_vocabulary"],
                serde_json::json!({"seats": ["clarity", "scope"], "sections": ["goals", "frontmatter"]})
            );
        }

        #[test]
        fn a_template_without_a_vocabulary_compiles_to_the_same_json() {
            let f = write_temp(&source(""));
            let t = compile(f.path(), true).unwrap();
            assert!(t.review_vocabulary.is_empty());
            let json = serde_json::to_value(&t).unwrap();
            assert!(
                json.get("review_vocabulary").is_none(),
                "no key, so the hash is unchanged"
            );
        }

        #[test]
        fn malformed_duplicated_or_unknown_entries_are_errors() {
            for bad in [
                "review_vocabulary:\n  seats: [\"has space\"]\n",
                "review_vocabulary:\n  sections: [\"/abs\"]\n",
                "review_vocabulary:\n  seats: [\"\"]\n",
                "review_vocabulary:\n  seats: [a, a]\n",
                "review_vocabulary:\n  seat: [a]\n",
            ] {
                let f = write_temp(&source(bad));
                let err = compile(f.path(), true).unwrap_err().to_string();
                assert!(
                    err.contains("review_vocabulary") || err.contains("unknown field"),
                    "{bad}: {err}"
                );
            }
            let many: Vec<String> = (0..=crate::template::types::REVIEW_VOCABULARY_MAX)
                .map(|i| format!("s{i}"))
                .collect();
            let f = write_temp(&source(&format!(
                "review_vocabulary:\n  seats: [{}]\n",
                many.join(", ")
            )));
            let err = compile(f.path(), true).unwrap_err().to_string();
            assert!(err.contains("at most"), "{err}");
        }
    }

    // -----------------------------------------------------------------------
    // Variable declarations: values:, pattern:, rebind:
    // -----------------------------------------------------------------------

    mod variable_constraints {
        use super::*;

        /// The compiled JSON of existing fixtures, captured before `values:`,
        /// `pattern:`, and `rebind:` existed. A template that declares none of
        /// them must compile to the same bytes, or every existing session's
        /// template hash stops matching its cache entry.
        #[test]
        fn compile_output_is_unchanged_for_templates_without_constraints() {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"));
            for name in ["hello-koto", "skip-if-vars"] {
                let source = root
                    .join("test/functional/fixtures/templates")
                    .join(format!("{name}.md"));
                let snapshot = root
                    .join("tests/fixtures/compile-snapshot")
                    .join(format!("{name}.json"));
                let compiled = compile(&source, false).unwrap();
                let json = serde_json::to_string_pretty(&compiled).unwrap();
                if std::env::var_os("KOTO_UPDATE_COMPILE_SNAPSHOT").is_some() {
                    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
                    std::fs::write(&snapshot, &json).unwrap();
                }
                let expected = std::fs::read_to_string(&snapshot).unwrap();
                assert_eq!(json, expected, "compiled output of {name} changed");
            }
        }

        /// A one-state template whose only variable is declared by `decl`
        /// (YAML lines indented under the variable name).
        fn template_with_variable(decl: &str) -> String {
            format!(
                "---\nname: t\nversion: \"1.0\"\ninitial_state: done\nvariables:\n  X:\n{}\nstates:\n  done:\n    terminal: true\n---\n\n## done\n\nDone {{{{X}}}}.\n",
                decl.lines()
                    .map(|l| format!("    {}", l))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        }

        fn compile_decl(decl: &str) -> anyhow::Result<CompiledTemplate> {
            let f = write_temp(&template_with_variable(decl));
            compile(f.path(), true)
        }

        fn compile_err(decl: &str) -> String {
            match compile_decl(decl) {
                Ok(_) => panic!("declaration should be refused:\n{decl}"),
                Err(e) => e.to_string(),
            }
        }

        #[test]
        fn declared_constraints_reach_the_compiled_template() {
            let t = compile_decl("values: [yes, no]\ndefault: \"no\"\nrebind: true").unwrap();
            let x = &t.variables["X"];
            assert_eq!(x.values, vec!["yes".to_string(), "no".to_string()]);
            assert!(x.rebind);
            let t = compile_decl("pattern: \"[a-z]+\"\nrequired: true").unwrap();
            assert_eq!(t.variables["X"].pattern, "[a-z]+");
        }

        #[test]
        fn an_unknown_key_is_refused_naming_the_variable_and_key() {
            let err = compile_err("valuez: [a]");
            assert!(err.contains("X"), "{err}");
            assert!(err.contains("valuez"), "{err}");
        }

        #[test]
        fn values_and_pattern_together_are_refused() {
            let err = compile_err("values: [a]\npattern: \"a\"\nrequired: true");
            assert!(
                err.contains("\"X\"") && err.contains("at most one"),
                "{err}"
            );
        }

        #[test]
        fn an_empty_values_list_is_refused() {
            let err = compile_err("values: []\nrequired: true");
            assert!(
                err.contains("\"X\"") && err.contains("must not be empty"),
                "{err}"
            );
        }

        #[test]
        fn a_values_entry_outside_the_allowlist_is_refused() {
            let err = compile_err("values: [ok, \"a;b\"]\nrequired: true");
            assert!(err.contains("\"X\"") && err.contains("a;b"), "{err}");
        }

        #[test]
        fn an_invalid_pattern_is_refused() {
            let err = compile_err("pattern: \"[a-\"\nrequired: true");
            assert!(
                err.contains("\"X\"") && err.contains("not a valid regular expression"),
                "{err}"
            );
        }

        #[test]
        fn a_lookaround_pattern_is_refused() {
            let err = compile_err("pattern: \"(?=a)a\"\nrequired: true");
            assert!(err.contains("\"X\""), "{err}");
        }

        #[test]
        fn a_pattern_matches_the_whole_value() {
            let t = compile_decl("pattern: \"[a-z]+\"\nrequired: true").unwrap();
            let x = &t.variables["X"];
            assert!(x.satisfies_constraint("abc"));
            assert!(!x.satisfies_constraint("abc-1"));
        }

        #[test]
        fn a_default_outside_the_constraint_is_refused() {
            let err = compile_err("values: [\"yes\", \"no\"]\ndefault: maybe");
            assert!(err.contains("\"X\""), "{err}");
            assert!(err.contains("maybe"), "{err}");
            assert!(err.contains("values:[yes,no]"), "{err}");
        }

        #[test]
        fn an_optional_variable_whose_constraint_rejects_empty_needs_a_default() {
            let err = compile_err("values: [\"yes\", \"no\"]");
            assert!(err.contains("\"X\"") && err.contains("optional"), "{err}");
            // A constraint admitting the empty value compiles without one.
            compile_decl("pattern: \"([1-9]|[1-4][0-9]|50)?\"").unwrap();
            // So does a required variable, which is never materialized empty.
            compile_decl("values: [\"yes\", \"no\"]\nrequired: true").unwrap();
        }

        #[test]
        fn rebind_accepts_only_a_boolean() {
            let err = compile_err("rebind: \"yes\"");
            assert!(err.contains("rebind"), "{err}");
            compile_decl("rebind: true").unwrap();
        }

        #[test]
        fn a_capture_cannot_write_a_declared_rebind_variable() {
            let src = "---\nname: t\nversion: \"1.0\"\ninitial_state: work\nvariables:\n  MERGE:\n    values: [\"true\", \"false\"]\n    default: \"false\"\n    rebind: true\nstates:\n  work:\n    default_action:\n      command: \"echo true\"\n      capture_stdout_as: MERGE\n    transitions:\n      - target: done\n  done:\n    terminal: true\n---\n\n## work\n\nWork.\n\n## done\n\nDone.\n";
            let f = write_temp(src);
            let err = compile(f.path(), true).unwrap_err().to_string();
            assert!(err.contains("MERGE") && err.contains("collides"), "{err}");
        }
    }

    /// Write a parent template source to `<dir>/<parent_file>` alongside a
    /// default child template at `<dir>/<child_file>`. Returns the
    /// `TempDir` (to keep it alive) and the parent template path.
    ///
    /// The child is a minimal valid template; by default it includes a
    /// terminal state with `skipped_marker: true` so F5 does not fire.
    /// Pass `child_src` to override with a template that should trigger F5
    /// or exercise other child-compile behavior.
    fn write_parent_with_child(
        parent_src: &str,
        parent_file: &str,
        child_file: &str,
        child_src: Option<&str>,
    ) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let child = child_src.unwrap_or(
            r#"---
name: child
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
      - target: skipped
  done:
    terminal: true
  skipped:
    terminal: true
    skipped_marker: true
---

## start

Do work.

## done

Complete.

## skipped

Skipped.
"#,
        );
        std::fs::write(dir.path().join(child_file), child).unwrap();
        let parent_path = dir.path().join(parent_file);
        std::fs::write(&parent_path, parent_src).unwrap();
        (dir, parent_path)
    }

    #[test]
    fn valid_template_compiles_correctly() {
        let src = r#"---
name: quick-task
version: "1.0"
description: A focused task workflow
initial_state: assess

variables:
  TASK:
    description: What to build
    required: true

states:
  assess:
    transitions:
      - target: done
  done:
    terminal: true
---

## assess

Analyze the task: {{TASK}}

## done

Work is complete.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();

        assert_eq!(result.format_version, 1);
        assert_eq!(result.name, "quick-task");
        assert_eq!(result.version, "1.0");
        assert_eq!(result.initial_state, "assess");
        assert!(result.states.contains_key("assess"));
        assert!(result.states.contains_key("done"));

        let assess = &result.states["assess"];
        assert_eq!(assess.directive, "Analyze the task: {{TASK}}");
        assert_eq!(assess.transitions.len(), 1);
        assert_eq!(assess.transitions[0].target, "done");
        assert!(assess.transitions[0].when.is_none());

        let done = &result.states["done"];
        assert!(done.terminal);
        assert_eq!(done.directive, "Work is complete.");

        let var = &result.variables["TASK"];
        assert!(var.required);
        assert_eq!(var.description, "What to build");
    }

    #[test]
    fn missing_name_returns_error() {
        let src = r#"---
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
---

## start

Hello.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("missing required field: name"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn missing_initial_state_returns_error() {
        let src = r#"---
name: test
version: "1.0"
states:
  start:
    terminal: true
---

## start

Hello.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string()
                .contains("missing required field: initial_state"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn invalid_yaml_returns_error() {
        let src = r#"---
name: [broken yaml
version: "1.0"
---
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("invalid YAML") || err.to_string().contains("YAML"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn no_frontmatter_returns_error() {
        let src = "This is not a valid template.\n";
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("front-matter"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn unknown_gate_type_returns_error() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
    gates:
      my_gate:
        type: unknown_type
---

## start

Directive.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("unsupported gate type"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn field_not_empty_gate_rejected() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
    gates:
      my_gate:
        type: field_not_empty
---

## start

Directive.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unsupported gate type"), "got: {}", msg);
        assert!(msg.contains("accepts/when"), "got: {}", msg);
    }

    #[test]
    fn field_equals_gate_rejected() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
    gates:
      my_gate:
        type: field_equals
---

## start

Directive.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unsupported gate type"), "got: {}", msg);
        assert!(msg.contains("accepts/when"), "got: {}", msg);
    }

    #[test]
    fn command_gate_empty_command_returns_error() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
    gates:
      my_gate:
        type: command
        command: ""
---

## start

Directive.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("command must not be empty"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn compiled_json_round_trips() {
        let src = r#"---
name: round-trip
version: "2.0"
initial_state: only
states:
  only:
    terminal: true
---

## only

The one and only state.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();
        let json = serde_json::to_string(&compiled).unwrap();
        let restored: CompiledTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(compiled, restored);
    }

    #[test]
    fn undefined_transition_target_returns_error() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: nonexistent
---

## start

Hello.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("undefined transition target"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn state_missing_directive_returns_error() {
        let src = r#"---
name: test
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
  orphan:
    terminal: true
---

## start

Hello.
"#;
        // orphan has no ## orphan heading in body
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        assert!(
            err.to_string().contains("orphan") && err.to_string().contains("directive"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn accepts_when_integration_compiles() {
        let src = r#"---
name: review
version: "1.0"
initial_state: analyze
states:
  analyze:
    integration: delegate_review
    accepts:
      decision:
        type: enum
        values: [proceed, escalate]
        required: true
    transitions:
      - target: deploy
        when:
          decision: proceed
      - target: review
        when:
          decision: escalate
  deploy:
    transitions:
      - target: done
  review:
    transitions:
      - target: done
  done:
    terminal: true
---

## analyze

Review the results.

## deploy

Deploy to production.

## review

Escalate to senior review.

## done

Complete.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();

        let analyze = &result.states["analyze"];
        assert_eq!(analyze.integration, Some("delegate_review".to_string()));
        assert!(analyze.accepts.is_some());
        let accepts = analyze.accepts.as_ref().unwrap();
        assert!(accepts.contains_key("decision"));
        let schema = &accepts["decision"];
        assert_eq!(schema.field_type, "enum");
        assert!(schema.required);
        assert_eq!(schema.values, vec!["proceed", "escalate"]);

        assert_eq!(analyze.transitions.len(), 2);
        assert_eq!(analyze.transitions[0].target, "deploy");
        assert!(analyze.transitions[0].when.is_some());
        let when = analyze.transitions[0].when.as_ref().unwrap();
        assert_eq!(when["decision"], serde_json::json!("proceed"));
    }

    #[test]
    fn command_gate_alongside_accepts_when() {
        // A gate with gates.* routing alongside agent accepts/when compiles in strict mode.
        let src = r#"---
name: mixed
version: "1.0"
initial_state: check
states:
  check:
    accepts:
      decision:
        type: enum
        values: [go, stop]
        required: true
    transitions:
      - target: done
        when:
          gates.ci.exit_code: 0
      - target: halt
        when:
          gates.ci.exit_code: 1
    gates:
      ci:
        type: command
        command: ./check-ci.sh
  done:
    terminal: true
  halt:
    terminal: true
---

## check

Check the environment and decide.

## done

Proceed.

## halt

Stop.
"#;
        let f = write_temp(src);
        compile(f.path(), true).unwrap();
    }

    #[test]
    fn compiled_json_round_trips_with_evidence_routing() {
        let src = r#"---
name: evidence-rt
version: "1.0"
initial_state: decide
states:
  decide:
    accepts:
      choice:
        type: enum
        values: [a, b]
        required: true
    transitions:
      - target: path_a
        when:
          choice: a
      - target: path_b
        when:
          choice: b
    integration: my_tool
  path_a:
    transitions:
      - target: done
  path_b:
    transitions:
      - target: done
  done:
    terminal: true
---

## decide

Pick a path.

## path_a

Path A.

## path_b

Path B.

## done

Complete.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();
        let json = serde_json::to_string(&compiled).unwrap();
        let restored: CompiledTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(compiled, restored);
    }

    #[test]
    fn details_marker_splits_directive_and_details() {
        let src = r#"---
name: details-test
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do the main task.

<!-- details -->

Here are some extra guidelines:
- Step 1
- Step 2

## done

Work is complete.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();

        let work = &result.states["work"];
        assert_eq!(work.directive, "Do the main task.");
        assert_eq!(
            work.details,
            "Here are some extra guidelines:\n- Step 1\n- Step 2"
        );

        // State without marker should have empty details.
        let done = &result.states["done"];
        assert_eq!(done.directive, "Work is complete.");
        assert!(done.details.is_empty());
    }

    #[test]
    fn no_details_marker_produces_empty_details() {
        let src = r#"---
name: no-details
version: "1.0"
initial_state: only
states:
  only:
    terminal: true
---

## only

Just a directive, no details marker here.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();

        let only = &result.states["only"];
        assert_eq!(only.directive, "Just a directive, no details marker here.");
        assert!(only.details.is_empty());
    }

    #[test]
    fn multiple_details_markers_only_first_splits() {
        let src = r#"---
name: multi-details
version: "1.0"
initial_state: work
states:
  work:
    terminal: true
---

## work

The directive part.

<!-- details -->

First details section.

<!-- details -->

This stays in details, not a second split.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();

        let work = &result.states["work"];
        assert_eq!(work.directive, "The directive part.");
        assert_eq!(
            work.details,
            "First details section.\n\n<!-- details -->\n\nThis stays in details, not a second split."
        );
    }

    #[test]
    fn compiled_json_round_trips_with_details() {
        let src = r#"---
name: round-trip-details
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Main directive.

<!-- details -->

Extra context for first visit.

## done

Complete.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();

        // Verify the details field is populated.
        assert_eq!(
            compiled.states["start"].details,
            "Extra context for first visit."
        );
        assert!(compiled.states["done"].details.is_empty());

        // Round-trip through JSON.
        let json = serde_json::to_string(&compiled).unwrap();
        let restored: CompiledTemplate = serde_json::from_str(&json).unwrap();
        assert_eq!(compiled, restored);

        // Verify details is present in JSON for start but absent for done.
        let json_val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(json_val["states"]["start"]["details"].is_string());
        assert!(json_val["states"]["done"].get("details").is_none());
    }

    // D5 integration: verify compile() propagates strict through to validate().
    // scenario-1 (strict=true): legacy-gate template fails compilation.
    // scenario-2 (strict=false): legacy-gate template compiles with a warning to stderr.
    #[test]
    fn compile_strict_true_errors_on_legacy_gate() {
        let src = r#"---
name: legacy
version: "1.0"
initial_state: work
states:
  work:
    gates:
      ci:
        type: command
        command: ./check.sh
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do work.

## done

Done.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("has no gates.* routing"),
            "expected D5 error, got: {}",
            msg
        );
        assert!(
            msg.contains("--allow-legacy-gates"),
            "error should hint at --allow-legacy-gates, got: {}",
            msg
        );
    }

    #[test]
    fn compile_strict_false_permits_legacy_gate() {
        let src = r#"---
name: legacy
version: "1.0"
initial_state: work
states:
  work:
    gates:
      ci:
        type: command
        command: ./check.sh
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Do work.

## done

Done.
"#;
        let f = write_temp(src);
        // strict=false: warning to stderr, but compile returns Ok.
        compile(f.path(), false).unwrap();
    }

    // -------------------------------------------------------------------
    // Issue 7 — tasks accepts type, materialize_children hook, and the
    // narrow deny_unknown_fields on SourceState.
    // -------------------------------------------------------------------

    #[test]
    fn tasks_typed_accepts_field_compiles() {
        // Minimal batch parent template: plan_and_await has a tasks-typed
        // accepts field and transitions out on a structured condition. The
        // compiler must accept `type: tasks`.
        let src = r#"---
name: batch-parent
version: "1.0"
initial_state: plan_and_await
states:
  plan_and_await:
    accepts:
      tasks:
        type: tasks
        required: true
    transitions:
      - target: done
        when:
          tasks: submitted
  done:
    terminal: true
---

## plan_and_await

Submit the task list.

## done

All done.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();
        let state = &compiled.states["plan_and_await"];
        let accepts = state.accepts.as_ref().unwrap();
        assert_eq!(accepts["tasks"].field_type, "tasks");
        assert!(accepts["tasks"].required);
    }

    /// A minimal batch-parent template body that satisfies every Issue 8
    /// E-rule: accepts `tasks` (type tasks, required), has a
    /// children-complete gate, routes on it, and is non-terminal.
    /// Callers override the inner fields to trip specific rules.
    fn batch_parent_src(hook_extra: &str, gate_present: bool) -> String {
        let gate_block = if gate_present {
            "    gates:\n      cc:\n        type: children-complete\n"
        } else {
            ""
        };
        format!(
            r#"---
name: batch-parent
version: "1.0"
initial_state: plan_and_await
states:
  plan_and_await:
    accepts:
      tasks:
        type: tasks
        required: true
{gate}    materialize_children:
      from_field: tasks
      default_template: child.md
{extra}    transitions:
      - target: done
        when:
          gates.cc.all_complete: true
  done:
    terminal: true
---

## plan_and_await

Submit tasks.

## done

Done.
"#,
            gate = gate_block,
            extra = hook_extra,
        )
    }

    #[test]
    fn materialize_children_hook_parses_with_default_policy() {
        // The hook declares from_field and default_template only; the
        // failure_policy defaults to skip_dependents.
        let src = batch_parent_src("", true);
        let (_dir, path) = write_parent_with_child(&src, "parent.md", "child.md", None);
        let compiled = compile(&path, true).unwrap();
        let state = &compiled.states["plan_and_await"];
        let hook = state.materialize_children.as_ref().unwrap();
        assert_eq!(hook.from_field, "tasks");
        assert_eq!(hook.default_template, "child.md");
        assert_eq!(
            hook.failure_policy,
            crate::template::types::FailurePolicy::SkipDependents
        );
    }

    #[test]
    fn materialize_children_hook_accepts_continue_policy() {
        // failure_policy: continue is the explicit opt-out.
        let src = batch_parent_src("      failure_policy: continue\n", true);
        let (_dir, path) = write_parent_with_child(&src, "parent.md", "child.md", None);
        let compiled = compile(&path, true).unwrap();
        let hook = compiled.states["plan_and_await"]
            .materialize_children
            .as_ref()
            .unwrap();
        assert_eq!(
            hook.failure_policy,
            crate::template::types::FailurePolicy::Continue
        );
    }

    #[test]
    fn template_without_materialize_children_has_none() {
        // A plain (non-batch) template compiles with materialize_children
        // set to None on every state.
        let src = r#"---
name: plain
version: "1.0"
initial_state: work
states:
  work:
    transitions:
      - target: done
  done:
    terminal: true
---

## work

Work.

## done

Done.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();
        assert!(compiled.states["work"].materialize_children.is_none());
        assert!(compiled.states["done"].materialize_children.is_none());
    }

    #[test]
    fn failure_and_skipped_marker_flags_parse() {
        // failure: true and skipped_marker: true are set on a terminal state.
        // Runtime validation of "meaningful only when terminal" lives with
        // compile rules (Issue 8); here we only verify the parse.
        let src = r#"---
name: parent
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: failed_marker
      - target: skipped
  failed_marker:
    terminal: true
    failure: true
  skipped:
    terminal: true
    skipped_marker: true
---

## start

Start.

## failed_marker

Failed.

## skipped

Skipped.
"#;
        let f = write_temp(src);
        let compiled = compile(f.path(), true).unwrap();
        assert!(compiled.states["failed_marker"].failure);
        assert!(!compiled.states["failed_marker"].skipped_marker);
        assert!(compiled.states["skipped"].skipped_marker);
        assert!(!compiled.states["skipped"].failure);
        // The non-terminal entry state leaves both flags false.
        assert!(!compiled.states["start"].failure);
        assert!(!compiled.states["start"].skipped_marker);
    }

    #[test]
    fn source_state_rejects_unknown_fields() {
        // deny_unknown_fields on SourceState catches typos at compile time.
        let src = r#"---
name: parent
version: "1.0"
initial_state: start
states:
  start:
    terminal: true
    materialize_childern: {}
---

## start

Hello.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        // Use the full Debug/chain format — the underlying serde unknown-field
        // error lives in the error chain beneath the "invalid YAML" wrapper.
        let msg = format!("{:#}", err);
        assert!(
            msg.contains("unknown field") || msg.contains("materialize_childern"),
            "expected unknown-field error, got: {}",
            msg
        );
    }

    #[test]
    fn source_materialize_children_rejects_unknown_fields() {
        // Inner spec also uses deny_unknown_fields.
        let src = r#"---
name: parent
version: "1.0"
initial_state: plan_and_await
states:
  plan_and_await:
    accepts:
      tasks:
        type: tasks
        required: true
    materialize_children:
      from_field: tasks
      default_template: child.md
      unknown_knob: 7
    transitions:
      - target: done
        when:
          tasks: submitted
  done:
    terminal: true
---

## plan_and_await

Submit.

## done

Done.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = format!("{:#}", err);
        assert!(
            msg.contains("unknown field") || msg.contains("unknown_knob"),
            "expected unknown-field error, got: {}",
            msg
        );
    }

    // ---------------------------------------------------------------------
    // Issue 8: E9 (default_template resolves) and F5 (skipped_marker
    // reachability) live in compile.rs because they need the source path.
    // ---------------------------------------------------------------------

    #[test]
    fn issue8_e9_valid_child_path_compiles() {
        // Positive case for E9: a valid child template next to the parent
        // compiles without error.
        let src = batch_parent_src("", true);
        let (_dir, path) = write_parent_with_child(&src, "parent.md", "child.md", None);
        compile(&path, true).expect("valid parent+child pair should compile");
    }

    #[test]
    fn issue8_e9_missing_child_file_is_rejected() {
        // E9 negative: child template does not exist on disk.
        let src = batch_parent_src("", true);
        // Write the parent without creating child.md.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("parent.md");
        std::fs::write(&path, &src).unwrap();
        let err = compile(&path, true).unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("E9:"), "expected E9 error, got: {}", msg);
    }

    #[test]
    fn issue8_e9_uncompilable_child_surfaces_nested_error() {
        // E9 negative: child exists but has a compile error of its own.
        // The E9 error wraps the child's error message so authors can
        // trace the root cause.
        let bad_child = r#"---
name: broken
version: "1.0"
initial_state: missing
states:
  start:
    terminal: true
---

## start

Hi.
"#;
        let src = batch_parent_src("", true);
        let (_dir, path) = write_parent_with_child(&src, "parent.md", "child.md", Some(bad_child));
        let err = compile(&path, true).unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("E9:"), "expected E9 error, got: {}", msg);
        // The child's own error message should be in the chain.
        assert!(
            msg.contains("initial_state") || msg.contains("missing"),
            "expected nested child error, got: {}",
            msg
        );
    }

    #[test]
    fn issue8_e9_self_referential_default_template_rejected() {
        // Guard against a parent naming itself as its own default_template.
        let src = batch_parent_src("", true);
        // Rename so default_template (`child.md`) resolves back to the parent.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("child.md");
        std::fs::write(&path, &src).unwrap();
        let err = compile(&path, true).unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("E9:"), "expected E9 error, got: {}", msg);
        assert!(
            msg.contains("parent template itself") || msg.contains("distinct"),
            "expected self-reference hint, got: {}",
            msg
        );
    }

    #[test]
    fn issue8_f5_child_with_skipped_marker_is_silent() {
        // Positive F5: the default child template includes a terminal
        // state with skipped_marker: true; compilation emits no F5 warning.
        let src = batch_parent_src("", true);
        let (_dir, path) = write_parent_with_child(&src, "parent.md", "child.md", None);
        // compile returns Ok; F5 is a stderr warning only when missing.
        compile(&path, true).expect("child with skipped_marker should compile cleanly");
    }

    #[test]
    fn issue8_f5_child_without_skipped_marker_compiles_with_warning() {
        // Negative F5: child lacks any skipped_marker terminal. Compile
        // still returns Ok because F5 is a warning, not an error.
        let child_no_marker = r#"---
name: child
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Work.

## done

Done.
"#;
        let src = batch_parent_src("", true);
        let (_dir, path) =
            write_parent_with_child(&src, "parent.md", "child.md", Some(child_no_marker));
        compile(&path, true).expect("F5 is a warning, not an error");
    }

    #[test]
    fn issue8_f5_skipped_marker_unreachable_still_warns() {
        // Child has a skipped_marker terminal, but it is not reachable
        // from initial_state via any transition chain. F5 should fire,
        // and compile still returns Ok.
        let child_unreachable = r#"---
name: child
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
  orphan_skip:
    terminal: true
    skipped_marker: true
---

## start

Work.

## done

Done.

## orphan_skip

Skipped (but unreachable).
"#;
        let src = batch_parent_src("", true);
        let (_dir, path) =
            write_parent_with_child(&src, "parent.md", "child.md", Some(child_unreachable));
        compile(&path, true).expect("F5 is a warning, not an error");
    }

    #[test]
    fn compiled_template_not_deny_unknown_fields() {
        // Decision 3 in the design: deny_unknown_fields is applied to
        // SourceState, NOT CompiledTemplate/TemplateState. A compile-cache
        // JSON with an extra field must still deserialize so that newer
        // binaries remain cache-compatible with older readers. This test
        // guards the invariant by directly constructing JSON with a future
        // field and deserializing.
        let json = serde_json::json!({
            "format_version": 1,
            "name": "future",
            "version": "9.9",
            "initial_state": "start",
            "states": {
                "start": {
                    "directive": "hi",
                    "terminal": true,
                    "some_future_field": ["yes"]
                }
            }
        });
        // If deny_unknown_fields were on CompiledTemplate/TemplateState this
        // would error; the test is that it does not.
        let _: CompiledTemplate = serde_json::from_value(json).unwrap();
    }

    // -------------------------------------------------------------------
    // Issue 1: skip_if field validation rules (E-SKIP-TERMINAL,
    // E-SKIP-NO-TRANSITIONS, E-SKIP-AMBIGUOUS, W-SKIP-GATE-ABSENT).
    // -------------------------------------------------------------------

    /// scenario-1: skip_if field accepted in a valid template without error.
    #[test]
    fn skip_if_valid_field_compiles() {
        let src = r#"---
name: skip-if-test
version: "1.0"
initial_state: decide
states:
  decide:
    accepts:
      verdict:
        type: enum
        values: [proceed, skip]
        required: true
    skip_if:
      verdict: proceed
    transitions:
      - target: done
        when:
          verdict: proceed
      - target: bypassed
        when:
          verdict: skip
  done:
    terminal: true
  bypassed:
    terminal: true
---

## decide

Make a decision.

## done

Done.

## bypassed

Bypassed.
"#;
        let f = write_temp(src);
        let result = compile(f.path(), true).unwrap();
        let decide = &result.states["decide"];
        assert!(decide.skip_if.is_some(), "skip_if should be Some");
        let skip_map = decide.skip_if.as_ref().unwrap();
        assert_eq!(skip_map.get("verdict"), Some(&serde_json::json!("proceed")));
    }

    /// scenario-2: E-SKIP-TERMINAL — skip_if on terminal state is rejected.
    #[test]
    fn skip_if_on_terminal_state_is_error() {
        let src = r#"---
name: skip-terminal
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
    skip_if:
      verdict: proceed
---

## start

Start.

## done

Done.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("E-SKIP-TERMINAL"),
            "expected E-SKIP-TERMINAL error, got: {}",
            msg
        );
        assert!(
            msg.contains("done"),
            "error should name the offending state, got: {}",
            msg
        );
    }

    /// scenario-3: E-SKIP-NO-TRANSITIONS — skip_if with no transitions is rejected.
    #[test]
    fn skip_if_with_no_transitions_is_error() {
        let src = r#"---
name: skip-no-transitions
version: "1.0"
initial_state: orphan
states:
  orphan:
    skip_if:
      verdict: proceed
    transitions: []
---

## orphan

No outgoing transitions.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("E-SKIP-NO-TRANSITIONS"),
            "expected E-SKIP-NO-TRANSITIONS error, got: {}",
            msg
        );
    }

    /// scenario-4: E-SKIP-AMBIGUOUS — skip_if values matching zero conditional transitions.
    #[test]
    fn skip_if_ambiguous_routing_is_error_zero_matches() {
        // All transitions are conditional and skip_if values match none of them.
        let src = r#"---
name: skip-ambiguous-zero
version: "1.0"
initial_state: decide
states:
  decide:
    accepts:
      verdict:
        type: enum
        values: [proceed, skip]
        required: true
    skip_if:
      verdict: unknown
    transitions:
      - target: done
        when:
          verdict: proceed
      - target: bypassed
        when:
          verdict: skip
  done:
    terminal: true
  bypassed:
    terminal: true
---

## decide

Make a decision.

## done

Done.

## bypassed

Bypassed.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("E-SKIP-AMBIGUOUS"),
            "expected E-SKIP-AMBIGUOUS error (zero matches), got: {}",
            msg
        );
    }

    /// scenario-5: E-SKIP-AMBIGUOUS — skip_if values matching more than one conditional transition.
    ///
    /// E-SKIP-AMBIGUOUS is validated before the mutual exclusivity check (Rule 4), so the
    /// compile() path can be used directly. We construct a template where both conditional
    /// transitions match the skip_if evidence — each transition's when clause is a subset
    /// of the skip_if map. The mutual exclusivity check would later reject transitions that
    /// share no fields, but E-SKIP-AMBIGUOUS fires first.
    #[test]
    fn skip_if_ambiguous_routing_is_error() {
        // Two conditional transitions with disjoint field keys; both match skip_if evidence.
        // Transition A: when: {verdict: proceed} — matches skip_if.verdict = proceed
        // Transition B: when: {mode: fast}       — matches skip_if.mode = fast
        // skip_if has both verdict and mode, so BOTH transitions match.
        // E-SKIP-AMBIGUOUS fires before the mutual exclusivity check.
        let src = r#"---
name: skip-ambiguous-multi
version: "1.0"
initial_state: decide
states:
  decide:
    accepts:
      verdict:
        type: enum
        values: [proceed, skip]
        required: true
      mode:
        type: enum
        values: [fast, slow]
        required: true
    skip_if:
      verdict: proceed
      mode: fast
    transitions:
      - target: fast_path
        when:
          verdict: proceed
      - target: slow_path
        when:
          mode: fast
  fast_path:
    terminal: true
  slow_path:
    terminal: true
---

## decide

Make a decision.

## fast_path

Fast.

## slow_path

Slow.
"#;
        let f = write_temp(src);
        let err = compile(f.path(), true).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("E-SKIP-AMBIGUOUS"),
            "expected E-SKIP-AMBIGUOUS error (multiple matches), got: {}",
            msg
        );
    }

    /// scenario-6: W-SKIP-GATE-ABSENT — skip_if key referencing undeclared gate name produces a warning (not an error).
    #[test]
    fn skip_if_gate_absent_produces_warning_not_error() {
        // skip_if references gates.missing_gate.exists but no gate named
        // missing_gate is declared on the state. This should compile
        // successfully (warning only, not error).
        let src = r#"---
name: skip-gate-absent
version: "1.0"
initial_state: check
states:
  check:
    skip_if:
      gates.missing_gate.exists: true
    transitions:
      - target: done
  done:
    terminal: true
---

## check

Check the context.

## done

Done.
"#;
        let f = write_temp(src);
        // W-SKIP-GATE-ABSENT is a warning, not an error — compile succeeds.
        compile(f.path(), true).expect("W-SKIP-GATE-ABSENT should warn but not fail compilation");
    }

    // -------------------------------------------------------------------
    // koto#204: transition context_assignments
    // -------------------------------------------------------------------

    /// A two-state template whose `start` state carries `state_extra` (YAML
    /// at state indentation, e.g. an accepts block) and the `transitions`
    /// list given, indented under `transitions:`.
    fn assignment_template(state_extra: &str, transitions: &str) -> String {
        format!(
            r#"---
name: assign
version: "1.0"
initial_state: start
variables:
  TOPIC:
    default: t
states:
  start:
{state_extra}    transitions:
{transitions}
  done:
    terminal: true
---

## start

Work.

## done

Done.
"#
        )
    }

    fn compile_src(src: &str) -> anyhow::Result<CompiledTemplate> {
        let f = write_temp(src);
        compile(f.path(), true)
    }

    // -----------------------------------------------------------------
    // wait
    // -----------------------------------------------------------------

    /// A template whose `hold` state carries `wait` (YAML under `wait:`)
    /// and whose terminal `done` carries `done_extra`.
    fn wait_template(wait: &str, done_extra: &str) -> String {
        format!(
            r#"---
name: waits
version: "1.0"
initial_state: hold
states:
  hold:
    wait:
{wait}    transitions:
      - target: done
  done:
    terminal: true
{done_extra}---

## hold

Hold.

## done

Done.
"#
        )
    }

    #[test]
    fn wait_compiles_into_the_state_as_written() {
        let t = compile_src(&wait_template(
            "      - kind: session\n        children: true\n      \
             - kind: checks\n        ref: \"{{PR}}\"\n        checks: [build]\n        \
             signal: { kind: watcher, name: ci }\n",
            "",
        ))
        .unwrap();
        let wait = serde_json::to_value(&t.states["hold"].wait).unwrap();
        assert_eq!(
            wait,
            serde_json::json!([
                {"kind": "session", "children": true},
                {"kind": "checks", "signal": {"kind": "watcher", "name": "ci"},
                 "ref": "{{PR}}", "checks": ["build"]},
            ])
        );
        assert!(t.states["done"].wait.is_empty());
    }

    #[test]
    fn a_state_without_wait_serializes_no_wait_field() {
        let t = compile_src(&wait_template("      - kind: next-instruction\n", "")).unwrap();
        let json = serde_json::to_value(&t).unwrap();
        assert!(json["states"]["done"].get("wait").is_none());
        assert!(json["states"]["hold"].get("wait").is_some());
    }

    #[test]
    fn a_bad_wait_item_fails_compile_naming_the_state() {
        for (wait, says) in [
            (
                "      - kind: sesion\n        sessions: [a]\n",
                "unknown kind",
            ),
            (
                "      - kind: checks\n        checks: [build]\n",
                "`ref` is missing",
            ),
            ("      - kind: event\n", "`event` is missing"),
            (
                "      - kind: event\n        event: e\n        at: x\n",
                "`at` is not a field",
            ),
            ("      - checks: [build]\n", "`kind` is missing"),
            ("      - kind: time\n        at: tomorrow\n", "RFC 3339"),
            (
                "      - kind: next-instruction\n      - kind: event\n        event: e\n",
                "can't be combined",
            ),
        ] {
            let err = compile_src(&wait_template(wait, ""))
                .expect_err(wait)
                .to_string();
            assert!(err.contains("state \"hold\": wait:"), "{wait}: {err}");
            assert!(err.contains(says), "{wait}: {err}");
        }
    }

    #[test]
    fn an_unknown_wait_field_fails_compile_naming_the_state() {
        let err = compile_src(&wait_template(
            "      - kind: event\n        event: e\n        bogus: 1\n",
            "",
        ))
        .expect_err("unknown field")
        .to_string();
        assert!(err.contains("states.hold.wait[0]"), "{err}");
        assert!(err.contains("unknown field `bogus`"), "{err}");
    }

    #[test]
    fn an_empty_wait_or_one_on_a_terminal_state_is_refused() {
        let err = compile_src(&wait_template("      []\n", ""))
            .expect_err("empty")
            .to_string();
        assert!(
            err.contains("state \"hold\": wait: the list is empty"),
            "{err}"
        );
        let err = compile_src(&wait_template(
            "      - kind: next-instruction\n",
            "    wait:\n      - kind: next-instruction\n",
        ))
        .expect_err("terminal")
        .to_string();
        assert!(
            err.contains("state \"done\": wait: a terminal state"),
            "{err}"
        );
    }

    // -----------------------------------------------------------------
    // directive_rules and capture_allow_empty
    // -----------------------------------------------------------------

    /// A template whose `work` state carries `rules` (YAML under
    /// `directive_rules:`, or nothing) and is reached from `probe`, whose
    /// action captures `NOTE`. `TOPIC` is a declared variable.
    fn directive_rules_template(rules: &str, action_extra: &str) -> String {
        format!(
            r#"---
name: directive-rules
version: "1.0"
initial_state: probe
variables:
  TOPIC:
    default: t
states:
  probe:
    default_action:
      command: "echo note"
      capture_stdout_as: NOTE
{action_extra}    transitions:
      - target: work
  work:
{rules}    transitions:
      - target: done
  done:
    terminal: true
---

## probe

Probe.

## work

Work. {{{{NOTE}}}}

## done

Done.
"#
        )
    }

    fn one_rule(fields: &str) -> String {
        format!("    directive_rules:\n      - {}\n", fields)
    }

    const FULL_RULE: &str =
        "{rule_id: probe/ack-value, check: probe_ack, extent: full, when_set: NOTE}";

    #[test]
    fn directive_rules_compile_into_the_state() {
        let t = compile_src(&directive_rules_template(&one_rule(FULL_RULE), "")).unwrap();
        let rules = &t.states["work"].directive_rules;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].rule_id, "probe/ack-value");
        assert_eq!(rules[0].check, "probe_ack");
        assert_eq!(
            rules[0].extent,
            crate::template::decider_check::RuleLevel::Full
        );
        assert_eq!(rules[0].when_set, "NOTE");
    }

    #[test]
    fn directive_rules_accept_both_extents_and_a_declared_variable() {
        let rules = "    directive_rules:\n      \
             - {rule_id: a, check: c, extent: summary, when_set: TOPIC}\n      \
             - {rule_id: b, check: c, extent: full, when_set: NOTE}\n";
        let t = compile_src(&directive_rules_template(rules, "")).unwrap();
        let extents: Vec<&str> = t.states["work"]
            .directive_rules
            .iter()
            .map(|r| r.extent.as_str())
            .collect();
        assert_eq!(extents, vec!["summary", "full"]);
    }

    #[test]
    fn a_directive_rule_missing_a_field_is_refused_naming_it() {
        let all = [
            ("rule_id", "a"),
            ("check", "c"),
            ("extent", "full"),
            ("when_set", "NOTE"),
        ];
        for missing in ["rule_id", "check", "extent", "when_set"] {
            let fields: Vec<String> = all
                .iter()
                .filter(|(k, _)| *k != missing)
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            let entry = format!("{{{}}}", fields.join(", "));
            let err = compile_src(&directive_rules_template(&one_rule(&entry), ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-MISSING"), "{missing}: {err}");
            assert!(
                err.contains(&format!("missing {missing}")),
                "{missing}: {err}"
            );
        }
    }

    #[test]
    fn a_directive_rule_id_outside_the_bounds_is_refused() {
        let long = "r".repeat(129);
        for id in ["\"\"", "\"  \"", long.as_str()] {
            let entry = format!("{{rule_id: {id}, check: c, extent: full, when_set: NOTE}}");
            let err = compile_src(&directive_rules_template(&one_rule(&entry), ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-ID"), "{id}: {err}");
        }
        let at_bound = "r".repeat(128);
        let entry = format!("{{rule_id: {at_bound}, check: c, extent: full, when_set: NOTE}}");
        compile_src(&directive_rules_template(&one_rule(&entry), "")).unwrap();
    }

    #[test]
    fn a_directive_rule_check_that_is_not_name_shaped_is_refused() {
        for check in [
            "\"has space\"",
            "\"/abs\"",
            "\"~home\"",
            "\"\"",
            "\"semi;colon\"",
        ] {
            let entry = format!("{{rule_id: a, check: {check}, extent: full, when_set: NOTE}}");
            let err = compile_src(&directive_rules_template(&one_rule(&entry), ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-CHECK"), "{check}: {err}");
        }
    }

    #[test]
    fn a_directive_rule_extent_outside_summary_and_full_is_refused() {
        for extent in ["Full", "SUMMARY", "most", "\"\""] {
            let entry = format!("{{rule_id: a, check: c, extent: {extent}, when_set: NOTE}}");
            let err = compile_src(&directive_rules_template(&one_rule(&entry), ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-EXTENT"), "{extent}: {err}");
        }
    }

    #[test]
    fn a_directive_rule_when_set_must_name_a_variable_or_a_capture() {
        for name in ["MISSING", "SESSION_DIR"] {
            let entry = format!("{{rule_id: a, check: c, extent: full, when_set: {name}}}");
            let err = compile_src(&directive_rules_template(&one_rule(&entry), ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-WHEN-SET"), "{name}: {err}");
        }
    }

    #[test]
    fn directive_rules_that_are_not_a_list_of_entries_are_refused() {
        for value in [
            "    directive_rules:\n      rule_id: a\n",
            "    directive_rules: probe/ack-value\n",
            "    directive_rules: []\n",
            "    directive_rules:\n      - probe/ack-value\n",
            "    directive_rules:\n      - {rule_id: a, check: c, extent: full, when_set: NOTE, extra: x}\n",
            "    directive_rules:\n      - {rule_id: 7, check: c, extent: full, when_set: NOTE}\n",
        ] {
            let err = compile_src(&directive_rules_template(value, ""))
                .unwrap_err()
                .to_string();
            assert!(err.contains("E-DIRECTIVE-RULE-SHAPE"), "{value}: {err}");
        }
    }

    #[test]
    fn capture_allow_empty_compiles_beside_a_capture() {
        let t = compile_src(&directive_rules_template(
            "",
            "      capture_allow_empty: true\n",
        ))
        .unwrap();
        assert!(
            t.states["probe"]
                .default_action
                .as_ref()
                .unwrap()
                .capture_allow_empty
        );
    }

    #[test]
    fn capture_allow_empty_without_a_capture_is_refused() {
        let src = assignment_template(
            "    default_action:\n      command: \"true\"\n      capture_allow_empty: true\n",
            "      - target: done",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("capture_allow_empty needs capture_stdout_as"),
            "{err}"
        );
    }

    #[test]
    fn a_template_without_the_new_fields_omits_them_from_compiled_json() {
        let t = compile_src(&directive_rules_template("", "")).unwrap();
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains("directive_rules"), "got: {json}");
        assert!(!json.contains("capture_allow_empty"), "got: {json}");
    }

    const DETAIL_ACCEPTS: &str = "    accepts:\n      detail:\n        type: string\n";
    const CI_GATE: &str =
        "    gates:\n      ci:\n        type: command\n        command: \"true\"\n";

    #[test]
    fn transition_unknown_field_is_refused_naming_state_target_and_field() {
        let src = assignment_template(
            "",
            "      - target: done\n        context_assignment:\n          a: b",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(err.contains("\"start\""), "state missing: {err}");
        assert!(err.contains("\"done\""), "target missing: {err}");
        assert!(err.contains("context_assignment"), "field missing: {err}");
    }

    #[test]
    fn transition_context_assignments_compile_into_the_transition() {
        let src = assignment_template(
            &format!("{DETAIL_ACCEPTS}{CI_GATE}"),
            "      - target: done\n        when:\n          gates.ci.exit_code: 0\n        context_assignments:\n          outcome: landed\n          reason: \"blocked: ${evidence.detail}\"\n          code: ${gates.ci.exit_code}\n          topic: \"{{TOPIC}}\"\n          count: 3",
        );
        let t = compile_src(&src).unwrap();
        let a = &t.states["start"].transitions[0].context_assignments;
        assert_eq!(a["outcome"], "landed");
        assert_eq!(a["reason"], "blocked: ${evidence.detail}");
        assert_eq!(a["code"], "${gates.ci.exit_code}");
        assert_eq!(a["topic"], "{{TOPIC}}");
        assert_eq!(a["count"], "3");
    }

    #[test]
    fn template_without_assignments_omits_the_field_from_compiled_json() {
        let src = assignment_template("", "      - target: done");
        let json = serde_json::to_string(&compile_src(&src).unwrap()).unwrap();
        assert!(!json.contains("context_assignments"), "got: {json}");
    }

    // -------------------------------------------------------------------
    // clear_on_entry (DESIGN-koto-ci-wait-stale-keys.md)
    // -------------------------------------------------------------------

    #[test]
    fn clear_on_entry_compiles_into_the_state_in_declared_order() {
        let src = assignment_template(
            "    clear_on_entry: [review.json, notes/summary.md]\n",
            "      - target: done",
        );
        let t = compile_src(&src).unwrap();
        assert_eq!(
            t.states["start"].clear_on_entry,
            vec!["review.json".to_string(), "notes/summary.md".to_string()]
        );
    }

    #[test]
    fn template_without_clear_on_entry_omits_the_field_from_compiled_json() {
        let src = assignment_template("", "      - target: done");
        let json = serde_json::to_string(&compile_src(&src).unwrap()).unwrap();
        assert!(!json.contains("clear_on_entry"), "got: {json}");
    }

    #[test]
    fn clear_on_entry_refuses_a_variable_reference() {
        let src = assignment_template(
            "    clear_on_entry: [\"{{TOPIC}}.json\"]\n",
            "      - target: done",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(err.contains("\"start\""), "state missing: {err}");
        assert!(err.contains("{{TOPIC}}.json"), "key missing: {err}");
        assert!(err.contains("variable reference"), "reason missing: {err}");
    }

    #[test]
    fn clear_on_entry_refuses_a_key_outside_the_context_key_grammar() {
        for bad in ["/lead.md", "a//b", "../up", "a b"] {
            let src = assignment_template(
                &format!("    clear_on_entry: [\"{bad}\"]\n"),
                "      - target: done",
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(err.contains("\"start\""), "{bad}: state missing: {err}");
            assert!(
                err.contains("not a valid context key"),
                "{bad}: reason missing: {err}"
            );
        }
    }

    #[test]
    fn template_keys_under_the_reserved_prefix_are_refused() {
        for key in ["koto/links/dispatched-by/x", "KOTO/notes", "koto"] {
            let src = assignment_template(
                &format!("    clear_on_entry: [\"{key}\"]\n"),
                "      - target: done",
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(err.contains("reserved prefix 'koto/'"), "{key}: {err}");

            let src = assignment_template(
                "",
                &format!(
                    "      - target: done\n        context_assignments:\n          \"{key}\": x"
                ),
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(err.contains("reserved prefix 'koto/'"), "{key}: {err}");
        }
    }

    #[test]
    fn clear_on_entry_refuses_an_empty_list() {
        let src = assignment_template("    clear_on_entry: []\n", "      - target: done");
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(err.contains("\"start\""), "state missing: {err}");
        assert!(err.contains("at least one key"), "reason missing: {err}");
    }

    #[test]
    fn clear_on_entry_refuses_a_duplicate_key() {
        let src = assignment_template(
            "    clear_on_entry: [review.json, review.json]\n",
            "      - target: done",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(err.contains("\"start\""), "state missing: {err}");
        assert!(err.contains("\"review.json\""), "key missing: {err}");
        assert!(err.contains("more than once"), "reason missing: {err}");
    }

    #[test]
    fn clear_on_entry_refuses_a_terminal_state() {
        let src = r#"---
name: assign
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
    clear_on_entry: [review.json]
---

## start

Work.

## done

Done.
"#;
        let err = compile_src(src).unwrap_err().to_string();
        assert!(err.contains("\"done\""), "state missing: {err}");
        assert!(err.contains("terminal"), "reason missing: {err}");
    }

    #[test]
    fn clear_on_entry_refuses_a_key_a_transition_assigns() {
        let src = assignment_template(
            "    clear_on_entry: [outcome]\n",
            "      - target: done\n        context_assignments:\n          outcome: landed",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("\"start\" -> \"done\""),
            "transition missing: {err}"
        );
        assert!(err.contains("\"outcome\""), "key missing: {err}");
        assert!(err.contains("also assigned"), "reason missing: {err}");
    }

    // -------------------------------------------------------------------
    // poll on command gates (DESIGN-koto-ci-wait-stale-keys.md)
    // -------------------------------------------------------------------

    /// A `start` state with one gate `ci` of `gate_type` carrying `poll_yaml`
    /// (at poll-field indentation) and optional `extra` state YAML.
    fn poll_template(gate_type: &str, gate_body: &str, poll_yaml: &str, extra: &str) -> String {
        assignment_template(
            &format!(
                "    gates:\n      ci:\n        type: {gate_type}\n{gate_body}        poll:\n{poll_yaml}{extra}"
            ),
            "      - target: done\n        when:\n          gates.ci.exit_code: 0",
        )
    }

    const CMD: &str = "        command: ./ci-status.sh\n";

    fn not_ready_template(gate_type: &str, gate_body: &str) -> String {
        assignment_template(
            &format!("    gates:\n      ci:\n        type: {gate_type}\n{gate_body}"),
            "      - target: done\n        when:\n          gates.ci.exit_code: 0",
        )
    }

    #[test]
    fn not_ready_exit_codes_compile_onto_a_command_gate_and_are_omitted_when_absent() {
        let src = not_ready_template(
            "command",
            &format!("{CMD}        not_ready_exit_codes: [2, 4]\n"),
        );
        let compiled = compile_src(&src).unwrap();
        let gate = compiled
            .states
            .values()
            .find_map(|s| s.gates.get("ci"))
            .unwrap();
        assert_eq!(gate.not_ready_exit_codes, vec![2, 4]);

        let plain = compile_src(&not_ready_template("command", CMD)).unwrap();
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("not_ready_exit_codes"), "{json}");
    }

    #[test]
    fn not_ready_exit_codes_are_refused_off_a_command_gate_and_out_of_range() {
        let cases = [
            (
                not_ready_template(
                    "context-exists",
                    "        key: notes\n        not_ready_exit_codes: [2]\n",
                ),
                "not_ready_exit_codes is only allowed on a command gate",
            ),
            (
                not_ready_template(
                    "command",
                    &format!("{CMD}        not_ready_exit_codes: [0]\n"),
                ),
                "must hold exit codes between 1 and 255, found 0",
            ),
            (
                not_ready_template(
                    "command",
                    &format!("{CMD}        not_ready_exit_codes: [2, 256]\n"),
                ),
                "must hold exit codes between 1 and 255, found 256",
            ),
        ];
        for (src, want) in cases {
            let err = format!("{:#}", compile_src(&src).unwrap_err());
            assert!(err.contains(want), "want {want:?} in {err}");
        }
    }

    #[test]
    fn poll_compiles_onto_a_command_gate_with_defaults_filled() {
        let src = poll_template(
            "command",
            CMD,
            "          interval_secs: 30\n          timeout_secs: 3600\n",
            "",
        );
        let t = compile_src(&src).unwrap();
        let poll = t.states["start"].gates["ci"].poll.clone().unwrap();
        assert_eq!(
            poll,
            PollSpec {
                interval_secs: 30,
                timeout_secs: 3600,
                hold_secs: 0,
                pending_exit_code: 75,
            }
        );
    }

    #[test]
    fn poll_keeps_a_declared_hold_and_pending_code() {
        let src = poll_template(
            "command",
            CMD,
            "          interval_secs: 5\n          timeout_secs: 60\n          hold_secs: 60\n          pending_exit_code: 8\n",
            "",
        );
        let poll = compile_src(&src).unwrap().states["start"].gates["ci"]
            .poll
            .clone()
            .unwrap();
        assert_eq!((poll.hold_secs, poll.pending_exit_code), (60, 8));
    }

    #[test]
    fn gate_without_poll_omits_the_field_from_compiled_json() {
        let src = assignment_template(
            CI_GATE,
            "      - target: done\n        when:\n          gates.ci.exit_code: 0",
        );
        let json = serde_json::to_string(&compile_src(&src).unwrap()).unwrap();
        assert!(!json.contains("\"poll\""), "got: {json}");
    }

    #[test]
    fn poll_is_refused_on_a_gate_that_is_not_a_command_gate() {
        let src = assignment_template(
            "    gates:\n      ci:\n        type: context-exists\n        key: note\n        poll:\n          interval_secs: 1\n          timeout_secs: 5\n",
            "      - target: done\n        when:\n          gates.ci.exists: true",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("\"start\" gate \"ci\""),
            "location missing: {err}"
        );
        assert!(
            err.contains("only allowed on a command gate"),
            "reason missing: {err}"
        );
    }

    #[test]
    fn poll_refuses_out_of_range_settings() {
        let cases = [
            ("          interval_secs: 0\n          timeout_secs: 5\n", "interval_secs must be at least 1"),
            ("          interval_secs: 1\n          timeout_secs: 0\n", "timeout_secs must be at least 1"),
            (
                "          interval_secs: 1\n          timeout_secs: 5\n          hold_secs: 6\n",
                "hold_secs (6) must not exceed timeout_secs (5)",
            ),
            (
                "          interval_secs: 1\n          timeout_secs: 5\n          pending_exit_code: 0\n",
                "pending_exit_code must be between 1 and 255",
            ),
            (
                "          interval_secs: 1\n          timeout_secs: 5\n          pending_exit_code: 256\n",
                "pending_exit_code must be between 1 and 255",
            ),
        ];
        for (poll, want) in cases {
            let src = poll_template("command", CMD, poll, "");
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(
                err.contains("\"start\" gate \"ci\""),
                "{want}: location missing: {err}"
            );
            assert!(err.contains(want), "{want}: got: {err}");
        }
    }

    #[test]
    fn poll_refuses_an_unknown_key() {
        let src = poll_template(
            "command",
            CMD,
            "          interval_secs: 1\n          timeout_secs: 5\n          intervall: 3\n",
            "",
        );
        assert!(compile_src(&src).is_err());
    }

    #[test]
    fn poll_is_refused_beside_a_polling_default_action() {
        let src = poll_template(
            "command",
            CMD,
            "          interval_secs: 1\n          timeout_secs: 5\n",
            "    default_action:\n      command: ./build.sh\n      polling:\n        interval_secs: 1\n        timeout_secs: 5\n",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("default_action declares polling"),
            "got: {err}"
        );
    }

    #[test]
    fn assignment_key_must_be_a_usable_context_key() {
        let src = assignment_template(
            "",
            "      - target: done\n        context_assignments:\n          \"bad key\": x",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("bad key") && err.contains("is not usable"),
            "got: {err}"
        );
    }

    #[test]
    fn assignment_value_must_not_be_a_mapping_or_sequence() {
        for value in ["{a: b}", "[a, b]"] {
            let src = assignment_template(
                "",
                &format!(
                    "      - target: done\n        context_assignments:\n          k: {value}"
                ),
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(err.contains("must be a string"), "{value}: {err}");
        }
    }

    #[test]
    fn assignment_evidence_field_must_be_declared_in_accepts() {
        // With an accepts block that lacks the field, and with none at all.
        for extra in [DETAIL_ACCEPTS, ""] {
            let src = assignment_template(
                extra,
                "      - target: done\n        context_assignments:\n          r: ${evidence.missing}",
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(
                err.contains("\"start\"")
                    && err.contains("\"done\"")
                    && err.contains("\"missing\"")
                    && err.contains("not declared in accepts"),
                "got: {err}"
            );
        }
    }

    #[test]
    fn assignment_gate_must_be_declared_on_the_state() {
        let src = assignment_template(
            "",
            "      - target: done\n        context_assignments:\n          r: ${gates.ci.exit_code}",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("references gate \"ci\" which is not declared in this state"),
            "got: {err}"
        );
    }

    #[test]
    fn assignment_variable_must_be_declared() {
        let src = assignment_template(
            "",
            "      - target: done\n        context_assignments:\n          r: \"{{NOPE}}\"",
        );
        let err = compile_src(&src).unwrap_err().to_string();
        assert!(
            err.contains("is not declared in the template's variables block"),
            "got: {err}"
        );
    }

    #[test]
    fn assignment_other_namespaces_are_refused() {
        for reference in ["${context.x}", "${foo.bar}", "${gates.ci}"] {
            let src = assignment_template(
                CI_GATE,
                &format!(
                    "      - target: done\n        when:\n          gates.ci.exit_code: 0\n        context_assignments:\n          r: \"{reference}\""
                ),
            );
            let err = compile_src(&src).unwrap_err().to_string();
            assert!(err.contains("unsupported reference"), "{reference}: {err}");
        }
    }

    // -----------------------------------------------------------------
    // overridable: false on gates
    // -----------------------------------------------------------------

    /// A one-state template whose `check` state declares the given gate
    /// body (already indented to sit under `gates: g:`).
    fn gate_template(gate_body: &str) -> String {
        format!(
            "---\nname: ov\nversion: \"1.0\"\ninitial_state: check\nstates:\n  check:\n    gates:\n      g:\n{}    transitions:\n      - target: done\n  done:\n    terminal: true\n---\n\n## check\n\nCheck.\n\n## done\n\nDone.\n",
            gate_body
        )
    }

    fn compile_err(src: &str) -> String {
        let f = write_temp(src);
        compile(f.path(), false)
            .expect_err("template should fail to compile")
            .to_string()
    }

    #[test]
    fn overridable_false_compiles_on_every_gate_type() {
        let bodies = [
            "        type: command\n        command: \"true\"\n",
            "        type: context-exists\n        key: some.key\n",
            "        type: context-matches\n        key: some.key\n        pattern: \"^ok$\"\n",
            "        type: children-complete\n",
            "        type: request-leg\n        request: req-a\n        leg: scope\n",
        ];
        for body in bodies {
            let src = gate_template(&format!("{}        overridable: false\n", body));
            let f = write_temp(&src);
            let compiled = compile(f.path(), false)
                .unwrap_or_else(|e| panic!("gate {:?} should compile: {}", body, e));
            let gate = &compiled.states["check"].gates["g"];
            assert!(
                !gate.overridable,
                "gate {:?} should be non-overridable",
                body
            );
            let json = serde_json::to_value(gate).unwrap();
            assert_eq!(json["overridable"], serde_json::json!(false));
        }
    }

    #[test]
    fn overridable_defaults_to_true_and_is_omitted_from_json() {
        let src = gate_template("        type: command\n        command: \"true\"\n");
        let f = write_temp(&src);
        let compiled = compile(f.path(), false).unwrap();
        let gate = &compiled.states["check"].gates["g"];
        assert!(gate.overridable);
        let json = serde_json::to_value(gate).unwrap();
        assert!(json.get("overridable").is_none(), "got {}", json);

        let explicit = gate_template(
            "        type: command\n        command: \"true\"\n        overridable: true\n",
        );
        let f = write_temp(&explicit);
        let compiled_explicit = compile(f.path(), false).unwrap();
        assert_eq!(
            serde_json::to_string_pretty(&compiled_explicit).unwrap(),
            serde_json::to_string_pretty(&compiled).unwrap(),
            "overridable: true must compile byte-identical to omitting it"
        );
    }

    #[test]
    fn misspelled_overridable_key_is_rejected_naming_state_gate_and_key() {
        let err = compile_err(&gate_template(
            "        type: command\n        command: \"true\"\n        overrideable: false\n",
        ));
        assert!(err.contains("\"check\""), "state missing: {}", err);
        assert!(err.contains("\"g\""), "gate missing: {}", err);
        assert!(err.contains("\"overrideable\""), "key missing: {}", err);
        assert!(err.contains("unknown key"), "{}", err);
    }

    #[test]
    fn overridable_rejects_non_boolean_values() {
        for value in ["\"no\"", "no", "\"false\"", "0", "[false]"] {
            let err = compile_err(&gate_template(&format!(
                "        type: command\n        command: \"true\"\n        overridable: {}\n",
                value
            )));
            assert!(
                err.contains("overridable must be a boolean"),
                "value {} gave: {}",
                value,
                err
            );
            assert!(
                err.contains("\"check\"") && err.contains("\"g\""),
                "{}",
                err
            );
        }
    }

    #[test]
    fn override_default_on_non_overridable_gate_is_rejected() {
        let err = compile_err(&gate_template(
            "        type: command\n        command: \"true\"\n        overridable: false\n        override_default:\n          exit_code: 0\n          error: \"\"\n",
        ));
        assert!(err.contains("override_default"), "{}", err);
        assert!(err.contains("overridable: false"), "{}", err);
        assert!(
            err.contains("\"check\"") && err.contains("\"g\""),
            "{}",
            err
        );
    }

    #[test]
    fn override_default_on_overridable_gate_still_compiles() {
        let src = gate_template(
            "        type: command\n        command: \"true\"\n        overridable: true\n        override_default:\n          exit_code: 0\n          error: \"\"\n",
        );
        let f = write_temp(&src);
        compile(f.path(), false).expect("override_default on an overridable gate is fine");
    }

    // -----------------------------------------------------------------
    // request-leg gates, payload paths, and D4 for non-overridable gates
    // -----------------------------------------------------------------

    mod request_leg_gate {
        use super::*;

        /// A template whose `run` state is `state_yaml` (indented to sit
        /// under `run:`), with terminals `scoped`, `declined`, `absent`,
        /// and `other`, and a declared `REQ` variable.
        fn template(state_yaml: &str) -> String {
            format!(
                "---\nname: leg\nversion: \"1.0\"\ninitial_state: run\nvariables:\n  REQ:\n    default: req-a\nstates:\n  run:\n{state_yaml}  scoped:\n    terminal: true\n  declined:\n    terminal: true\n  absent:\n    terminal: true\n  other:\n    terminal: true\n---\n\n## run\n\nRun.\n\n## scoped\n\nScoped.\n\n## declined\n\nDeclined.\n\n## absent\n\nAbsent.\n\n## other\n\nOther.\n"
            )
        }

        /// A `run` state with one gate `g` (body indented under `g:`) and
        /// the given transitions block.
        fn state(gate_body: &str, transitions: &str) -> String {
            format!("    gates:\n      g:\n{gate_body}    transitions:\n{transitions}")
        }

        const LEG_GATE: &str =
            "        type: request-leg\n        request: \"{{REQ}}\"\n        leg: scope\n";
        const OUTCOME_ARMS: &str = "      - target: scoped\n        when:\n          gates.g.payload.outcome: scoped\n      - target: declined\n        when:\n          gates.g.payload.outcome: declined\n";

        fn compile_src(src: &str, strict: bool) -> anyhow::Result<CompiledTemplate> {
            let f = write_temp(src);
            compile(f.path(), strict)
        }

        fn err(src: &str, strict: bool) -> String {
            compile_src(src, strict)
                .expect_err("template should fail to compile")
                .to_string()
        }

        fn non_overridable(body: &str) -> String {
            format!("{body}        overridable: false\n")
        }

        #[test]
        fn a_request_leg_gate_with_request_and_leg_compiles() {
            let src = template(&state(&non_overridable(LEG_GATE), OUTCOME_ARMS));
            let compiled = compile_src(&src, true).expect("the /deliver scope_run shape");
            let gate = &compiled.states["run"].gates["g"];
            assert_eq!(gate.gate_type, "request-leg");
            assert_eq!(gate.request, "{{REQ}}");
            assert_eq!(gate.leg, "scope");
            let json = serde_json::to_value(gate).unwrap();
            assert_eq!(json["request"], "{{REQ}}");
            assert_eq!(json["leg"], "scope");
            assert!(json.get("expect").is_none());
        }

        #[test]
        fn request_and_leg_are_required() {
            for body in [
                "        type: request-leg\n        leg: scope\n",
                "        type: request-leg\n        request: req-a\n",
                "        type: request-leg\n        request: \"\"\n        leg: scope\n",
                "        type: request-leg\n        request: req-a\n        leg: \"\"\n",
            ] {
                let e = err(&template(&state(body, OUTCOME_ARMS)), false);
                assert!(
                    e.contains("\"run\"") && e.contains("\"g\"") && e.contains("non-empty"),
                    "{e}"
                );
            }
        }

        #[test]
        fn a_literal_request_or_leg_is_checked_against_the_store_rules() {
            let e = err(
                &template(&state(
                    "        type: request-leg\n        request: Req-A\n        leg: scope\n",
                    OUTCOME_ARMS,
                )),
                false,
            );
            assert!(e.contains("not a valid request id"), "{e}");
            let e = err(
                &template(&state(
                    "        type: request-leg\n        request: \"req/../a\"\n        leg: scope\n",
                    OUTCOME_ARMS,
                )),
                false,
            );
            assert!(e.contains("not a valid request id"), "{e}");
            let e = err(
                &template(&state(
                    "        type: request-leg\n        request: req-a\n        leg: \"-scope\"\n",
                    OUTCOME_ARMS,
                )),
                false,
            );
            assert!(e.contains("not a valid leg name"), "{e}");
        }

        #[test]
        fn a_reference_is_checked_for_declaration_not_for_shape() {
            // Declared: accepted even though `{{REQ}}` is not itself a valid id.
            compile_src(&template(&state(LEG_GATE, OUTCOME_ARMS)), false).unwrap();
            // Undeclared: refused, naming the field.
            let e = err(
                &template(&state(
                    "        type: request-leg\n        request: req-a\n        leg: \"{{NOPE}}\"\n",
                    OUTCOME_ARMS,
                )),
                false,
            );
            assert!(e.contains("NOPE") && e.contains("'leg'"), "{e}");
        }

        #[test]
        fn expect_must_map_keys_to_non_empty_scalar_lists() {
            let ok = format!("{LEG_GATE}        expect:\n          outcome: [scoped, declined]\n          n: [1, true]\n");
            let compiled = compile_src(&template(&state(&ok, OUTCOME_ARMS)), false).unwrap();
            let expect = compiled.states["run"].gates["g"].expect.clone().unwrap();
            assert_eq!(
                expect["outcome"],
                vec![serde_json::json!("scoped"), serde_json::json!("declined")]
            );

            let bad = [
                ("        expect: [a]\n", "must be a map"),
                ("        expect: {}\n", "at least one payload key"),
                (
                    "        expect:\n          outcome: scoped\n",
                    "must map to a list",
                ),
                (
                    "        expect:\n          outcome: []\n",
                    "at least one value",
                ),
                (
                    "        expect:\n          outcome: [{a: 1}]\n",
                    "non-scalar value",
                ),
                (
                    "        expect:\n          outcome: [[a]]\n",
                    "non-scalar value",
                ),
            ];
            for (expect, needle) in bad {
                let e = err(
                    &template(&state(&format!("{LEG_GATE}{expect}"), OUTCOME_ARMS)),
                    false,
                );
                assert!(e.contains(needle), "{expect:?}: {e}");
                assert!(e.contains("\"run\"") && e.contains("\"g\""), "{e}");
            }
        }

        #[test]
        fn a_request_leg_gate_without_routing_gets_d5() {
            let src = template(&state(LEG_GATE, "      - target: scoped\n"));
            let e = err(&src, true);
            assert!(e.contains("has no gates.* routing"), "{e}");
            compile_src(&src, false).expect("permissive mode only warns");
        }

        #[test]
        fn d3_accepts_payload_key_paths_on_a_request_leg_gate() {
            let arms = "      - target: scoped\n        when:\n          gates.g.payload.outcome: scoped\n      - target: declined\n        when:\n          gates.g.payload.detail.kind: declined\n          gates.g.payload.outcome: declined\n";
            compile_src(&template(&state(&non_overridable(LEG_GATE), arms)), true)
                .expect("one or more segments after payload");
        }

        #[test]
        fn d3_rejects_the_whole_payload_object() {
            let arms = "      - target: scoped\n        when:\n          gates.g.payload: scoped\n";
            let e = err(&template(&state(LEG_GATE, arms)), false);
            assert!(e.contains("object field \"payload\""), "{e}");
            // An object value is refused as a non-scalar, as today.
            let arms = "      - target: scoped\n        when:\n          gates.g.payload:\n            outcome: scoped\n";
            let e = err(&template(&state(LEG_GATE, arms)), false);
            assert!(e.contains("must be a scalar"), "{e}");
        }

        #[test]
        fn d3_still_rejects_deeper_paths_everywhere_else() {
            let invalid = "has invalid format; expected \"gates.<gate>.<field>\"";
            // Under another request-leg field.
            let arms =
                "      - target: scoped\n        when:\n          gates.g.status.x: success\n";
            assert!(err(&template(&state(LEG_GATE, arms)), false).contains(invalid));
            // An empty segment after payload.
            let arms = "      - target: scoped\n        when:\n          gates.g.payload..x: a\n";
            assert!(err(&template(&state(LEG_GATE, arms)), false).contains(invalid));
            // `payload` on other gate types.
            for body in [
                "        type: context-matches\n        key: k\n        pattern: x\n",
                "        type: command\n        command: \"true\"\n",
                "        type: children-complete\n",
            ] {
                let arms =
                    "      - target: scoped\n        when:\n          gates.g.payload.outcome: a\n";
                let e = err(&template(&state(body, arms)), false);
                assert!(e.contains(invalid), "{body:?}: {e}");
            }
        }

        #[test]
        fn a_mixed_when_clause_with_agent_evidence_compiles() {
            let src = template(
                "    accepts:\n      child_returned:\n        type: enum\n        values: [yes, no]\n        required: true\n    gates:\n      scope_leg:\n        type: request-leg\n        request: \"{{REQ}}\"\n        leg: scope\n        overridable: false\n    transitions:\n      - target: absent\n        when:\n          gates.scope_leg.bound: false\n          child_returned: \"yes\"\n      - target: scoped\n        when:\n          gates.scope_leg.bound: true\n          gates.scope_leg.payload.outcome: scoped\n",
            );
            compile_src(&src, true).expect("mixed gate and evidence arms compile");
        }

        // ----- D4 -----

        const D4_ERROR: &str = "no transition fires when all gates use override defaults";

        #[test]
        fn d4_exempts_arms_on_a_non_overridable_request_leg_gate() {
            let src = template(&state(&non_overridable(LEG_GATE), OUTCOME_ARMS));
            compile_src(&src, true).expect("the /deliver scope_run shape passes strict D4");
        }

        #[test]
        fn d4_still_fails_the_same_state_when_the_gate_is_overridable() {
            // The built-in default names no outcome, so nothing fires.
            let src = template(&state(LEG_GATE, OUTCOME_ARMS));
            let e = err(&src, true);
            assert!(e.contains(D4_ERROR), "{e}");
        }

        #[test]
        fn an_override_default_on_an_overridable_leg_gate_satisfies_d4() {
            let body = format!(
                "{LEG_GATE}        override_default:\n          found: true\n          disposition: resolved\n          bound: true\n          source: promoted\n          status: success\n          final_state: \"\"\n          template: \"\"\n          outcome: scoped\n          step: \"\"\n          reason: \"\"\n          valid: true\n          payload:\n            outcome: scoped\n          error: \"\"\n"
            );
            compile_src(&template(&state(&body, OUTCOME_ARMS)), true)
                .expect("the override default fires the scoped arm");
        }

        #[test]
        fn an_override_default_is_schema_checked_including_the_object_payload() {
            let body = format!(
                "{LEG_GATE}        override_default:\n          found: true\n          disposition: resolved\n          bound: true\n          source: promoted\n          status: success\n          final_state: \"\"\n          template: \"\"\n          outcome: scoped\n          step: \"\"\n          reason: \"\"\n          valid: true\n          payload: scoped\n          error: \"\"\n"
            );
            let e = err(&template(&state(&body, OUTCOME_ARMS)), false);
            assert!(
                e.contains("\"payload\"") && e.contains("expected: object"),
                "{e}"
            );
            let body = format!(
                "{LEG_GATE}        override_default:\n          found: true\n          error: \"\"\n"
            );
            let e = err(&template(&state(&body, OUTCOME_ARMS)), false);
            assert!(e.contains("missing required field"), "{e}");
        }

        const MATCHES_GATE: &str =
            "        type: context-matches\n        key: verdict\n        pattern: \"^merged$\"\n";
        const MATCHES_ARMS: &str =
            "      - target: other\n        when:\n          gates.g.matches: false\n";

        #[test]
        fn d4_exempts_arms_on_a_non_overridable_context_matches_gate() {
            let src = template(&state(&non_overridable(MATCHES_GATE), MATCHES_ARMS));
            compile_src(&src, true).expect("non-overridable context-matches is exempt");
        }

        #[test]
        fn d4_still_fails_the_overridable_context_matches_state() {
            let src = template(&state(MATCHES_GATE, MATCHES_ARMS));
            let e = err(&src, true);
            assert!(e.contains(D4_ERROR), "{e}");
        }

        #[test]
        fn d4_still_checks_arms_on_the_overridable_gate_of_a_mixed_state() {
            // `ci` is overridable and its only arm needs exit_code 1, which
            // its default (0) never gives; the non-overridable leg gate's
            // arm is left out of the check and cannot rescue the state.
            let src = template(
                "    gates:\n      ci:\n        type: command\n        command: \"true\"\n      leg:\n        type: request-leg\n        request: req-a\n        leg: scope\n        overridable: false\n    transitions:\n      - target: other\n        when:\n          gates.ci.exit_code: 1\n      - target: scoped\n        when:\n          gates.leg.payload.outcome: scoped\n          gates.ci.exit_code: 0\n",
            );
            let e = err(&src, true);
            assert!(e.contains(D4_ERROR), "{e}");

            // With the ci arm firing on its default, the state passes.
            let src = template(
                "    gates:\n      ci:\n        type: command\n        command: \"true\"\n      leg:\n        type: request-leg\n        request: req-a\n        leg: scope\n        overridable: false\n    transitions:\n      - target: other\n        when:\n          gates.ci.exit_code: 0\n      - target: scoped\n        when:\n          gates.leg.payload.outcome: scoped\n          gates.ci.exit_code: 1\n",
            );
            compile_src(&src, true).expect("the overridable arm fires on its default");
        }
    }

    // ---------------------------------------------------------------------
    // Decider declarations: a template that declares none is untouched.
    // ---------------------------------------------------------------------

    /// `template_hash` of `tests/fixtures/template-hash/no-decider.md`,
    /// captured by compiling it with the koto on main before decider blocks
    /// existed. The fixture has described enum, boolean, and string fields,
    /// gates, a capture, and variables, so any change to how an undeclared
    /// field compiles moves this hash.
    const NO_DECIDER_TEMPLATE_HASH: &str =
        "4c831681fe2c9ee56ed6bce3568f08b2e1c756ad080deb5f7b5e63378b1224d6";

    #[test]
    fn template_without_decider_keeps_its_template_hash() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/template-hash/no-decider.md");
        let compiled = compile(&path, true).expect("fixture compiles");
        let json = serde_json::to_string_pretty(&compiled).unwrap();
        assert!(!json.contains("\"decider\""));
        assert_eq!(
            crate::cache::sha256_hex(json.as_bytes()),
            NO_DECIDER_TEMPLATE_HASH
        );
    }
}

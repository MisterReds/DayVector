//! Validate declarative mod manifests and authorize their scoped data effects.
//! This crate never extracts archives, executes code or accepts raw I/O paths.

mod package;
pub use package::{ModPackage, MAX_PACKAGE_BYTES};
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub const MAX_MANIFEST_BYTES: usize = 48 * 1024;
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Permission {
    #[serde(rename = "ui.task_card.contribute")]
    TaskCard,
    #[serde(rename = "events.own_action")]
    OwnAction,
    #[serde(rename = "fields.own.write")]
    OwnWrite,
}

impl Permission {
    pub fn name(self) -> &'static str {
        match self {
            Self::TaskCard => "ui.task_card.contribute",
            Self::OwnAction => "events.own_action",
            Self::OwnWrite => "fields.own.write",
        }
    }
}

pub const HOST_API: Version = Version::new(1, 0, 0);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    manifest_version: String,
    id: String,
    version: String,
    host_api: String,
    permissions: Vec<Permission>,
    fields: Vec<Field>,
    ui: Vec<Node>,
    subscriptions: Vec<Subscription>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Boolean,
    String,
    Number,
    Date,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Field {
    key: String,
    #[serde(rename = "type")]
    kind: Kind,
    default: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    slot: Slot,
    kind: Widget,
    label: String,
    action: String,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Slot {
    TaskCard,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Widget {
    Button,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subscription {
    event: Event,
    action_id: String,
    effect: Effect,
}
#[derive(Debug, Deserialize)]
enum Event {
    #[serde(rename = "ui.own_action")]
    OwnAction,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Effect {
    SetOwnField { field: String, value: Value },
}

#[derive(Debug, PartialEq)]
pub struct OwnWrite<'a> {
    pub package: &'a str,
    pub key: &'a str,
    pub value: &'a Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Size,
    Depth,
    Syntax,
    UnsupportedVersion,
    HostMismatch,
    BadId,
    Limit,
    Duplicate,
    MissingGrant,
    Disabled,
    UnknownAction,
    BadValue,
    Archive,
}
type Result<T> = std::result::Result<T, Error>;

impl Manifest {
    pub fn read(bytes: &[u8], host_api: &Version) -> Result<Self> {
        enforce_bounds(bytes)?;
        let result: Self = serde_json::from_slice(bytes).map_err(|_| Error::Syntax)?;
        result.validate(host_api)?;
        Ok(result)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Validate portable values without granting any permissions or dispatching actions.
    pub fn accepts_field(&self, key: &str, value: &Value) -> bool {
        self.fields.iter().any(|f| f.key == key && matches_type(&f.kind, value))
    }

    pub fn requested_permissions(&self) -> &[Permission] {
        &self.permissions
    }

    /// Conservative first upgrade tier: no permission or stored-field migration.
    pub fn can_replace_without_migration(&self, next: &Self) -> bool {
        self.id == next.id
            && self.permissions.iter().collect::<BTreeSet<_>>()
                == next.permissions.iter().collect::<BTreeSet<_>>()
            && self.fields.len() == next.fields.len()
            && self.fields.iter().all(|field| next.fields.contains(field))
    }

    pub fn owned_buttons(&self) -> impl Iterator<Item = (&str, &str)> {
        self.ui
            .iter()
            .filter(|node| node.slot == Slot::TaskCard && node.kind == Widget::Button)
            .map(|node| (node.action.as_str(), node.label.as_str()))
    }

    /// Expects the current effective grants, re-read immediately before acting.
    /// The caller supplies the currently open task separately. A package cannot
    /// provide a task ID, name another package, or choose a host operation.
    pub fn authorize_own_action(
        &self,
        enabled: bool,
        grants: &BTreeSet<Permission>,
        action: &str,
    ) -> Result<OwnWrite<'_>> {
        if !enabled {
            return Err(Error::Disabled);
        }
        if ![
            Permission::TaskCard,
            Permission::OwnAction,
            Permission::OwnWrite,
        ]
        .iter()
        .all(|p| grants.contains(p) && self.permissions.contains(p))
        {
            return Err(Error::MissingGrant);
        }
        let sub = self
            .subscriptions
            .iter()
            .find(|s| s.action_id == action)
            .ok_or(Error::UnknownAction)?;
        match (&sub.event, &sub.effect) {
            (Event::OwnAction, Effect::SetOwnField { field, value }) => Ok(OwnWrite {
                package: &self.id,
                key: field,
                value,
            }),
        }
    }

    fn validate(&self, api: &Version) -> Result<()> {
        let manifest =
            Version::parse(&self.manifest_version).map_err(|_| Error::UnsupportedVersion)?;
        if manifest != Version::new(1, 0, 0) || Version::parse(&self.version).is_err() {
            return Err(Error::UnsupportedVersion);
        }
        let normalized = self
            .host_api
            .split_ascii_whitespace()
            .map(|part| part.trim_end_matches(','))
            .collect::<Vec<_>>()
            .join(", ");
        let req = VersionReq::parse(&normalized).map_err(|_| Error::HostMismatch)?;
        if !req.matches(api) {
            return Err(Error::HostMismatch);
        }
        if self.id.len() > 96 || self.id.split('.').count() < 3 || !self.id.split('.').all(valid_id)
        {
            return Err(Error::BadId);
        }
        if self.permissions.len() > 3
            || self.fields.len() > 32
            || self.ui.len() > 16
            || self.subscriptions.len() > 16
        {
            return Err(Error::Limit);
        }
        if !unique(self.permissions.iter())
            || !unique(self.fields.iter().map(|f| &f.key))
            || !unique(self.ui.iter().map(|n| &n.action))
            || !unique(self.subscriptions.iter().map(|s| &s.action_id))
        {
            return Err(Error::Duplicate);
        }
        for f in &self.fields {
            if !valid_id(&f.key) || !matches_type(&f.kind, &f.default) {
                return Err(Error::BadValue);
            }
        }
        for n in &self.ui {
            if !valid_id(&n.action)
                || n.label.trim().is_empty()
                || n.label.chars().count() > 80
                || n.label.chars().any(char::is_control)
            {
                return Err(Error::BadValue);
            }
        }
        if (!self.ui.is_empty() && !self.permissions.contains(&Permission::TaskCard))
            || (!self.subscriptions.is_empty()
                && ![Permission::OwnAction, Permission::OwnWrite]
                    .iter()
                    .all(|p| self.permissions.contains(p)))
        {
            return Err(Error::MissingGrant);
        }
        for s in &self.subscriptions {
            if !self.ui.iter().any(|n| n.action == s.action_id) {
                return Err(Error::UnknownAction);
            }
            let Effect::SetOwnField { field, value } = &s.effect;
            let f = self
                .fields
                .iter()
                .find(|f| &f.key == field)
                .ok_or(Error::BadId)?;
            if !matches_type(&f.kind, value) {
                return Err(Error::BadValue);
            }
        }
        Ok(())
    }
}

fn unique<T: Ord>(values: impl Iterator<Item = T>) -> bool {
    let mut seen = BTreeSet::new();
    values.into_iter().all(|v| seen.insert(v))
}

fn valid_id(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 32
        && input.as_bytes()[0].is_ascii_lowercase()
        && input
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn matches_type(kind: &Kind, data: &Value) -> bool {
    match kind {
        Kind::Boolean => data.is_boolean(),
        Kind::String => data
            .as_str()
            .is_some_and(|s| s.len() <= 1024 && !s.contains('\0')),
        Kind::Number => data
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.abs() <= 1e12),
        Kind::Date => data.as_str().is_some_and(valid_date),
    }
}

fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || b.iter()
            .enumerate()
            .any(|(i, x)| i != 4 && i != 7 && !x.is_ascii_digit())
    {
        return false;
    }
    let year = s[..4].parse::<u32>().unwrap_or(0);
    let month = s[5..7].parse::<u32>().unwrap_or(0);
    let day = s[8..].parse::<u32>().unwrap_or(0);
    let limit = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    year > 0 && (1..=limit).contains(&day)
}

fn enforce_bounds(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Error::Size);
    }
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for &b in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else {
            match b {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(Error::Depth);
                    }
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1).ok_or(Error::Syntax)?;
                }
                _ => (),
            }
        }
    }
    if depth != 0 || quoted {
        return Err(Error::Syntax);
    }
    Ok(())
}

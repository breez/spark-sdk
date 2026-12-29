//! Domains the server handles as another domain.
//!
//! A row in `domain_aliases` makes a domain an alias of another, its target.
//! Unless the server refuses the alias, [`rewrite_domain`] turns a request for
//! the alias into a request for the target, and makes the response name the
//! alias again. The handlers behind it work with the target, and read
//! [`ActualDomain`] where the domain the client knows matters.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    extract::{FromRequestParts, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::Value;
use tokio::sync::RwLock;
use tracing::{error, info};

use crate::repository::{DomainAliasConfig, LnurlRepository, LnurlRepositoryError};
use crate::routes::Host;

const REFRESH_INTERVAL: Duration = Duration::from_mins(1);

/// Every alias, by name.
pub type DomainAliases = HashMap<String, Alias>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alias {
    pub target: String,
    /// Why the server does not serve the domain. `None` when it does.
    pub refusal: Option<Refusal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Payers of an address under the domain would pay the target's user of
    /// the same name.
    HasNames,
    TargetIsAlias,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HasNames => "usernames are registered or held under the domain itself",
            Self::TargetIsAlias => "its target is an alias too",
        })
    }
}

/// The domain a request was sent to. It is the domain the client knows: a
/// wallet signs it and a payer reads it in an address. `Host` names the target
/// instead when the domain is an alias.
#[derive(Debug, Clone)]
pub struct ActualDomain(pub String);

/// A response with this extension holds text the server did not write, so
/// [`rewrite_domain`] leaves the domains in it as they are.
#[derive(Debug, Clone, Copy)]
pub struct Verbatim;

/// Load the aliases from the database and start a background task that
/// refreshes them. Returns the handle [`rewrite_domain`] reads.
pub async fn start<DB>(db: DB) -> Result<Arc<RwLock<DomainAliases>>, LnurlRepositoryError>
where
    DB: LnurlRepository + Send + Sync + 'static,
{
    let initial = load(&db).await?;
    log_changes(&DomainAliases::new(), &initial);
    let aliases = Arc::new(RwLock::new(initial));

    let refreshed = Arc::clone(&aliases);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REFRESH_INTERVAL).await;
            refresh_once(&db, &refreshed).await;
        }
    });

    Ok(aliases)
}

async fn load<DB>(db: &DB) -> Result<DomainAliases, LnurlRepositoryError>
where
    DB: LnurlRepository,
{
    Ok(to_map(db.list_domain_aliases().await?))
}

fn to_map(configs: Vec<DomainAliasConfig>) -> DomainAliases {
    let aliases: HashSet<String> = configs.iter().map(|config| config.domain.clone()).collect();
    configs
        .into_iter()
        .map(|config| {
            let refusal = refusal(&config, &aliases);
            let alias = Alias {
                target: config.target_domain,
                refusal,
            };
            (config.domain, alias)
        })
        .collect()
}

fn refusal(config: &DomainAliasConfig, aliases: &HashSet<String>) -> Option<Refusal> {
    if aliases.contains(&config.target_domain) {
        return Some(Refusal::TargetIsAlias);
    }
    if config.has_names {
        return Some(Refusal::HasNames);
    }
    None
}

async fn refresh_once<DB>(db: &DB, aliases: &RwLock<DomainAliases>)
where
    DB: LnurlRepository,
{
    let latest = match load(db).await {
        Ok(latest) => latest,
        Err(e) => {
            error!("Failed to refresh domain aliases: {e}");
            return;
        }
    };

    {
        let current = aliases.read().await;
        if *current == latest {
            return;
        }
        log_changes(&current, &latest);
    }

    *aliases.write().await = latest;
}

fn log_changes(current: &DomainAliases, latest: &DomainAliases) {
    for (domain, alias) in latest {
        if current.get(domain) == Some(alias) {
            continue;
        }
        let target = &alias.target;
        match alias.refusal {
            None => info!("domain '{domain}' is an alias of '{target}'"),
            Some(refusal) => {
                error!("not serving domain '{domain}', an alias of '{target}': {refusal}");
            }
        }
    }
    for domain in current.keys() {
        if !latest.contains_key(domain) {
            info!("domain alias removed: {domain}");
        }
    }
}

/// Handles a request for an alias as a request for its target, and names the
/// alias again in the response. A request for an alias the server refuses
/// stays as it is.
pub async fn rewrite_domain(
    State(aliases): State<Arc<RwLock<DomainAliases>>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let Ok(Host(host)) = Host::from_request_parts(&mut parts, &()).await else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let actual = host.trim().to_lowercase();
    parts.extensions.insert(ActualDomain(actual.clone()));

    let alias = aliases.read().await.get(&actual).cloned();
    let Some(Alias {
        target,
        refusal: None,
    }) = alias
    else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let Ok(host) = HeaderValue::from_str(&target) else {
        error!("domain '{actual}' is an alias of '{target}', which is no host");
        return next.run(Request::from_parts(parts, body)).await;
    };
    parts.headers.insert(header::HOST, host);

    let response = next.run(Request::from_parts(parts, body)).await;
    name_actual_domain(response, &target, &actual).await
}

/// Applies [`replace_domain`] to every string value in `response`'s JSON body,
/// so that it names `actual` instead of `target`.
async fn name_actual_domain(response: Response, target: &str, actual: &str) -> Response {
    if response.extensions().get::<Verbatim>().is_some() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = match to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(e) => {
            error!("failed to read a response body: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Ok(mut json) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    replace_domain_in_strings(&mut json, target, actual);
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(json.to_string()))
}

fn replace_domain_in_strings(json: &mut Value, from: &str, to: &str) {
    match json {
        Value::String(text) => *text = replace_domain(text, from, to),
        Value::Array(items) => {
            for item in items {
                replace_domain_in_strings(item, from, to);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                replace_domain_in_strings(field, from, to);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// `text` with `to` in place of `from` wherever `from` follows `@` or `://`
/// and no longer host name or port continues it. Those are the places of the
/// domain in an address and of the host in a URL.
///
/// A username can be spelled like a domain, but holds no `@` and no `://`, so
/// a username is never replaced.
pub fn replace_domain(text: &str, from: &str, to: &str) -> String {
    if from.is_empty() || from == to {
        return text.to_string();
    }
    // Lowercasing ASCII moves no byte, so offsets found here fit `text`.
    let lowercase = text.to_ascii_lowercase();
    let mut replaced = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, _) in lowercase.match_indices(from) {
        let end = start.saturating_add(from.len());
        if follows_at_or_scheme(&lowercase[..start]) && !continues_host(&lowercase[end..]) {
            replaced.push_str(&text[copied..start]);
            replaced.push_str(to);
            copied = end;
        }
    }
    replaced.push_str(&text[copied..]);
    replaced
}

fn follows_at_or_scheme(before: &str) -> bool {
    before.ends_with('@') || before.ends_with("://")
}

/// Whether `after`, the text behind a domain's name, makes that name the start
/// of a longer host: more of the label, another label, or a port.
fn continues_host(after: &str) -> bool {
    let mut chars = after.chars();
    match (chars.next(), chars.next()) {
        (Some(first), _) if first.is_ascii_alphanumeric() || first == '-' => true,
        (Some('.'), Some(second)) => second.is_ascii_alphanumeric(),
        (Some(':'), Some(second)) => second.is_ascii_digit(),
        _ => false,
    }
}

#[cfg(test)]
mod tests;

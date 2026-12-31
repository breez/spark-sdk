/// A username has only characters LUD-16 allows, and no dot at the start, at the
/// end or next to another dot. `+` is left out because it starts a tag:
/// `alice+shop` is the user `alice`. Only a lowercased name matches.
pub const USERNAME_VALIDATION_REGEX: &str = "^[a-z0-9_-]+(?:\\.[a-z0-9_-]+)*$";

pub struct User {
    pub domain: String,
    pub pubkey: String,
    pub name: String,
    /// `None` when the user gave no description.
    pub description: Option<String>,
}

/// The description payers read for `name@domain`: the one its user gave, or
/// else `Pay to name@domain`.
pub fn shown_description(name: &str, domain: &str, description: Option<&str>) -> String {
    description.map_or_else(|| format!("Pay to {name}@{domain}"), str::to_string)
}

#[cfg(test)]
mod tests;

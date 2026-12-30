use super::*;

fn find(text: &str) -> Finder {
    let mut finder = Finder::default();
    finder.visit_file(&syn::parse_file(text).unwrap());
    finder
}

#[test]
fn flags_a_debug_that_prints_a_secret() {
    let finder = find(
        "
            #[derive(Clone, std::fmt::Debug)]
            pub struct Proxy { pub host: String, pub password: Option<String> }

            #[cfg_attr(feature = \"x\", derive(Debug))]
            enum Auth { Basic { user: String, r#secret: String }, None }

            #[derive(macros::RedactedDebug)]
            struct Missed { #[redact] api_key: String, read_token: String }

            #[derive(macros::RedactedDebug)]
            struct Redacted { #[redact] api_key: String }

            #[derive(Debug)]
            struct Plain { host: String, read_token: Option<ReadToken> }

            #[cfg(test)]
            #[derive(Debug)]
            struct Fixture { mnemonic: String }

            #[cfg(test)]
            mod tests {
                #[derive(Debug)]
                struct Fixture { mnemonic: String }
            }

            #[cfg(test)]
            mod testing;
        ",
    );
    assert_eq!(finder.hits.len(), 3, "{:?}", finder.hits);
    assert!(finder.hits[0].starts_with("`Proxy` derives `Debug` over `password`"));
    assert!(finder.hits[1].starts_with("`Auth` derives `Debug` over `secret`"));
    assert!(finder.hits[2].starts_with("`Missed` derives `RedactedDebug`"));
    assert_eq!(finder.test_mods, ["testing"]);
}

#[test]
fn finds_the_files_of_declared_modules() {
    assert_eq!(child_dir(Path::new("a/src/lib.rs")), Path::new("a/src"));
    assert_eq!(child_dir(Path::new("a/src/x/mod.rs")), Path::new("a/src/x"));
    assert_eq!(child_dir(Path::new("a/src/x.rs")), Path::new("a/src/x"));
}

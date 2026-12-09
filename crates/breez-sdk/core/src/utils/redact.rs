use core::fmt;

/// Implements `Debug` for a struct, printing `<redacted>` for each field listed under
/// `secret`. It destructures every field, so a field added to the struct fails to
/// compile until it is listed here.
macro_rules! debug_redacted {
    ($ty:ident { $($field:ident),* $(,)? } secret { $($secret:ident),+ $(,)? }) => {
        impl core::fmt::Debug for $ty {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                let Self { $($field,)* $($secret,)+ } = self;
                f.debug_struct(stringify!($ty))
                    $(.field(stringify!($field), $field))*
                    $(.field(
                        stringify!($secret),
                        $crate::utils::redact::Redact::redacted($secret),
                    ))+
                    .finish()
            }
        }
    };
}
pub(crate) use debug_redacted;

pub(crate) trait Redact {
    fn redacted(&self) -> &'static dyn fmt::Debug;
}

impl Redact for String {
    fn redacted(&self) -> &'static dyn fmt::Debug {
        &"<redacted>"
    }
}

/// Shows whether the secret is set, never its value.
impl<T> Redact for Option<T> {
    fn redacted(&self) -> &'static dyn fmt::Debug {
        match self {
            Some(_) => &Some("<redacted>"),
            None => &None::<&str>,
        }
    }
}

#[cfg(test)]
mod tests {
    struct Login {
        user: String,
        password: String,
        token: Option<String>,
    }
    debug_redacted!(Login { user } secret { password, token });

    #[test]
    fn prints_secrets_redacted() {
        let login = Login {
            user: "alice".to_string(),
            password: "hunter2".to_string(),
            token: Some("t0k3n".to_string()),
        };
        assert_eq!(
            format!("{login:?}"),
            r#"Login { user: "alice", password: "<redacted>", token: Some("<redacted>") }"#
        );
        let login = Login {
            token: None,
            ..login
        };
        assert!(format!("{login:?}").ends_with("token: None }"));
    }
}

use super::*;

#[test]
fn secret_share_debug_redacts_share() {
    let share = Scalar::from(0xdead_beef_u64);
    let rendered = format!(
        "{:?}",
        SecretShare {
            threshold: 2,
            index: Scalar::ONE,
            share,
        }
    );
    assert!(!rendered.contains(&format!("{share:?}")), "{rendered}");
}

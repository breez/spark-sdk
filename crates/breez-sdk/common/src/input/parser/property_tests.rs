use std::mem::discriminant;

use proptest::prelude::*;

use crate::input::parser::InputParser;
use crate::input::{InputType, ParseError};
use crate::test_utils::mock_dns_resolver::MockDnsResolver;
use crate::test_utils::mock_rest_client::MockRestClient;

/// Inputs the parser recognizes without a network call, with whether the
/// whole input may be upper case, as bech32 allows and QR codes use.
const INPUTS: &[(&str, bool)] = &[
    ("1andreas3batLhQa2FawWjeyjCqyBzypd", false),
    ("bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj", true),
    (
        "bitcoin:bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj?amount=0.00001",
        true,
    ),
    (
        "bitcoin:1andreas3batLhQa2FawWjeyjCqyBzypd?amount=0.00001&label=Andreas",
        false,
    ),
    (
        "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz",
        true,
    ),
    (
        "lightning:lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz",
        true,
    ),
    (
        "lightning:lno1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese",
        true,
    ),
    (
        "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv",
        true,
    ),
    (
        "sparkrt1pgssyuuuhnrrdjswal5c3s3rafw9w3y5dd4cjy3duxlf7hjzkp0rqx6dc0nltx",
        true,
    ),
    (
        "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4excttvdankjm3lw3skw0tvdankjm3xdvcn6vtp8q6n2dfsx5mrjwtrxdjnqvtzv56rzcnyv3jrxv3sxqmkyenrvv6kve3exv6nqdtyv43nqcmzvdsnvdrzx33rsenxx5unqc3cxgeqgntfgu",
        true,
    ),
    (
        "keyauth://domain.com/lnurl-login?tag=login&k1=37b4c919f871c090830cc47b92a544a30097f03430bc39670b8ec0da89f01a81",
        false,
    ),
    ("0x742d35cc6634c0532925a3b844bc9e7595f0beb1", false),
];

const PREFIXES: &[&str] = &[
    "bitcoin:",
    "lightning:",
    "lnurlp:",
    "lnurlw://",
    "keyauth://",
    "https://",
    "$",
    "₿",
    "lnbc",
    "lno1",
    "lnurl1",
    "sp1q",
    "spark1",
];

const BIP21_KEYS: &[&str] = &[
    "amount",
    "label",
    "message",
    "lightning",
    "lno",
    "sp",
    "spark",
    "bc",
    "tb",
    "assetid",
    "req-x",
    "LIGHTNING",
    "",
];

/// Characters the parser splits on, and multibyte ones, so that a byte offset
/// can fall inside a character.
const CHARS: &str = "[a-zA-Z0-9:/?&=%@.$_ -]|₿|こ|é";

fn parse(input: &str) -> Result<InputType, ParseError> {
    let parser = InputParser::new(MockDnsResolver::new(), MockRestClient::new(), None);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(parser.parse(input))
}

/// A known input with characters inserted, removed or replaced.
fn edited_input() -> impl Strategy<Value = String> {
    (
        prop::sample::select(INPUTS),
        prop::collection::vec((any::<prop::sample::Index>(), 0u8..3, CHARS), 1..=4),
    )
        .prop_map(|((input, _), edits)| {
            let mut chars: Vec<char> = input.chars().collect();
            for (at, kind, replacement) in edits {
                let replacement = replacement.chars().next().unwrap();
                let i = at.index(chars.len());
                match kind {
                    0 => chars.insert(i, replacement),
                    1 => drop(chars.remove(i)),
                    _ => chars[i] = replacement,
                }
            }
            chars.into_iter().collect()
        })
}

/// A bitcoin: URI with parameters the parser reads, holding known inputs,
/// edited ones or random text.
fn bip21_input() -> impl Strategy<Value = String> {
    let key = prop::sample::select(BIP21_KEYS);
    let value = prop_oneof![
        prop::sample::select(INPUTS).prop_map(|(input, _)| input.to_string()),
        edited_input(),
        prop::collection::vec(CHARS, 0..=20).prop_map(|chars| chars.concat()),
    ];
    (
        prop_oneof![Just(""), Just("bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj")],
        prop::collection::vec((key, prop::option::of(value)), 0..=4),
    )
        .prop_map(|(address, params)| {
            let params: Vec<String> = params
                .into_iter()
                .map(|(key, value)| match value {
                    Some(value) => format!("{key}={value}"),
                    None => key.to_string(),
                })
                .collect();
            format!("bitcoin:{address}?{}", params.join("&"))
        })
}

fn whitespace() -> impl Strategy<Value = String> {
    "[ \t\r\n\u{a0}\u{3000}]{0,3}"
}

proptest! {
    #[test]
    fn parsing_never_panics(
        input in prop_oneof![
            prop::collection::vec(CHARS, 0..=80).prop_map(|chars| chars.concat()),
            (prop::sample::select(PREFIXES), prop::collection::vec(CHARS, 0..=80))
                .prop_map(|(prefix, chars)| format!("{prefix}{}", chars.concat())),
            edited_input(),
            bip21_input(),
        ],
    ) {
        drop(parse(&input));
    }

    /// The scheme in any case, the whole input in upper case where that is
    /// valid, and whitespace around it.
    #[test]
    fn classification_ignores_case_and_surrounding_whitespace(
        (input, may_be_upper) in prop::sample::select(INPUTS),
        upper in any::<bool>(),
        scheme_upper in prop::collection::vec(any::<bool>(), 10),
        leading in whitespace(),
        trailing in whitespace(),
    ) {
        let expected = parse(input);
        prop_assert!(expected.is_ok(), "{}: {:?}", input, expected);

        let mut variant = if upper && may_be_upper {
            input.to_uppercase()
        } else {
            input.to_string()
        };
        if let Some((scheme, rest)) = variant.split_once(':') {
            let scheme: String = scheme
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if scheme_upper.get(i) == Some(&true) {
                        c.to_ascii_uppercase()
                    } else {
                        c.to_ascii_lowercase()
                    }
                })
                .collect();
            variant = format!("{scheme}:{rest}");
        }
        let variant = format!("{leading}{variant}{trailing}");

        let actual = parse(&variant);
        let expected = discriminant(expected.as_ref().unwrap());
        prop_assert!(
            matches!(&actual, Ok(found) if discriminant(found) == expected),
            "{:?} reads as {:?}", variant, actual
        );
    }
}

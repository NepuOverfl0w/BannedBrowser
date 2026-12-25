//! What a response says about its own integrity: `Unencoded-Digest`
//! (draft-ietf-httpbis-unencoded-digest) and HTTP message signatures (RFC 9421) in the
//! profile of Signature-based Integrity (https://wicg.github.io/signature-based-sri/), whose
//! public keys a request's integrity metadata can ask for (`ed25519-…`).

use bb_url::percent::{utf8_percent_encode, EncodeSet};
use bb_url::Url;

use crate::net::HttpResponse;
use crate::structured::{
    combined, dictionary, get, serialize_dictionary, serialize_item, serialize_member, serialize_params,
    Dictionary, Item, Member, Params,
};

/// The `tag` of the signatures that are about integrity (§2.1.1).
const TAG: &str = "ed25519-integrity";
const DIGEST: &str = "unencoded-digest";

/// Fields that are Dictionaries, which a signature can cover in their canonical form (`sf`)
/// or one member of (`key`).
const DICTIONARIES: &[&str] = &[
    DIGEST,
    "content-digest",
    "repr-digest",
    "signature",
    "signature-input",
    "accept-signature",
    "integrity-policy",
    "integrity-policy-report-only",
    "reporting-endpoints",
    "cache-status",
    "priority",
];

/// A response's request, which its signatures can cover parts of.
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a Url,
}

/// The value of Accept-Signature (§2.2.2.1) for a request that takes only responses signed
/// with one of `keys`. (The draft says `type` for `tag` here; browsers send `tag`.)
pub fn accept_signature(keys: &[&str]) -> Option<String> {
    let one = |(i, key): (usize, &&str)| {
        let key = serialize_item(&Item::String(key.to_string()));
        format!("sig{i}=(\"{DIGEST}\";sf);keyid={key};tag=\"{TAG}\"")
    };
    let list: Vec<String> = keys.iter().enumerate().map(one).collect();
    (!list.is_empty()).then(|| list.join(", "))
}

/// Whether response `r` says something that [`verify`] checks.
pub fn makes_assertions(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(DIGEST) || k.eq_ignore_ascii_case("signature-input"))
}

/// Whether `r` is what its headers say it is (§2.4 "server-initiated checks"), and is signed
/// with one of `keys` if there are any (§2.1.3).
pub fn verify(request: &Request, r: &HttpResponse, keys: &[&str]) -> bool {
    // (A response without a body has none to compare: its digest is that of a GET's.)
    let bodyless = request.method == "HEAD" || matches!(r.status, 101 | 103 | 204 | 205 | 304);
    let digests = dictionary(&r.headers, DIGEST).unwrap_or_default();
    if !bodyless && !digests_match(&digests, &r.body) {
        return false;
    }
    let Some(signers) = signers(request, r, &digests) else { return false };
    keys.is_empty() || keys.iter().any(|k| signers.iter().any(|s| s == k))
}

/// §2.4.1 "verify Unencoded-Digest assertions": every SHA-256 and SHA-512 digest is `body`'s.
fn digests_match(digests: &Dictionary, body: &[u8]) -> bool {
    digests.iter().all(|(algorithm, value)| {
        let actual = match algorithm.as_str() {
            "sha-256" => bb_crypto::sha256(body).to_vec(),
            "sha-512" => bb_crypto::sha512(body).to_vec(),
            _ => return true,
        };
        matches!(value, Member::Item(Item::Bytes(b), _) if *b == actual)
    })
}

/// §2.4.2 "verify SRI message signature assertions": the keys (as `keyid` has them) that
/// signed the response, or None if one of its signatures isn't good. Signatures that aren't
/// about integrity, or not in its profile, don't count.
fn signers(request: &Request, r: &HttpResponse, digests: &Dictionary) -> Option<Vec<String>> {
    let inputs = dictionary(&r.headers, "signature-input").unwrap_or_default();
    let signatures = dictionary(&r.headers, "signature").unwrap_or_default();
    let mut signers = Vec::new();
    for (name, input) in &inputs {
        let Some(signature) = get(&signatures, name) else { continue };
        let Member::InnerList(components, params) = input else { continue };
        let covers_digest = components.iter().any(|(item, params)| {
            matches!(item, Item::String(s) if s == DIGEST)
                && matches!(params.as_slice(), [(k, Item::Boolean(true))] if k == "sf")
        });
        let tagged = matches!(get(params, "tag"), Some(Item::String(t)) if t == TAG);
        let Some(Item::String(keyid)) = get(params, "keyid") else { continue };
        let key = crate::window::base64_decode(keyid).and_then(|k| <[u8; 32]>::try_from(k).ok());
        let Some(key) = key.filter(|_| covers_digest && tagged && get(params, "alg").is_none()) else {
            continue;
        };
        // The signature is of the digest: one that isn't checked says nothing of the body.
        if !digests.iter().any(|(k, _)| matches!(k.as_str(), "sha-256" | "sha-512")) {
            return None;
        }
        if let Some(expires) = get(params, "expires") {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let now = now.map_or(0, |d| d.as_secs());
            if !matches!(expires, Item::Integer(t) if u64::try_from(*t).is_ok_and(|t| t > now)) {
                return None;
            }
        }
        let Member::Item(Item::Bytes(signature), _) = signature else { return None };
        let signature = <[u8; 64]>::try_from(signature.as_slice()).ok()?;
        let base = signature_base(request, r, components, params)?;
        if !bb_crypto::ed25519::verify(&key, base.as_bytes(), &signature) {
            return None;
        }
        signers.push(keyid.clone());
    }
    Some(signers)
}

/// RFC 9421 §2.5 "creating the signature base"; None if a component has no value.
fn signature_base(
    request: &Request,
    r: &HttpResponse,
    components: &[(Item, Params)],
    params: &Params,
) -> Option<String> {
    let mut base = String::new();
    let mut seen: Vec<String> = Vec::new();
    for (name, with) in components {
        let Item::String(name) = name else { return None };
        let identifier = serialize_item(&Item::String(name.clone())) + &serialize_params(with);
        if seen.contains(&identifier) {
            return None;
        }
        let value = if name.starts_with('@') {
            derived_component(request, r.status, name, with)
        } else {
            field_component(&r.headers, name, with)
        }?;
        if value.contains(['\r', '\n']) {
            return None;
        }
        base += &format!("{identifier}: {value}\n");
        seen.push(identifier);
    }
    let params = serialize_member(&Member::InnerList(components.to_vec(), params.clone()));
    Some(base + &format!("\"@signature-params\": {params}"))
}

/// RFC 9421 §2.1 the value of field `name` of the response.
fn field_component(headers: &[(String, String)], name: &str, params: &Params) -> Option<String> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let structured = || dictionary(headers, name).filter(|_| DICTIONARIES.contains(&name));
    match params.as_slice() {
        [] => combined(headers, name),
        // §2.1.1 and §2.1.2: strict serialization of the field, or of one of its members.
        [(k, Item::Boolean(true))] if k == "sf" => Some(serialize_dictionary(&structured()?)),
        [(k, Item::String(member))] if k == "key" => Some(serialize_member(get(&structured()?, member)?)),
        // §2.1.3 binary-wrapped fields.
        [(k, Item::Boolean(true))] if k == "bs" => {
            let fields: Vec<String> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| serialize_item(&Item::Bytes(v.trim_matches([' ', '\t']).as_bytes().to_vec())))
                .collect();
            (!fields.is_empty()).then(|| fields.join(", "))
        }
        // (Request fields and trailers aren't known here.)
        _ => None,
    }
}

/// RFC 9421 §2.2 the value of derived component `name`. All but the status are the
/// request's, which a response's signature says with `req` (§2.4).
fn derived_component(request: &Request, status: u16, name: &str, params: &Params) -> Option<String> {
    let url = request.url;
    if name == "@status" {
        return params.is_empty().then(|| status.to_string());
    }
    if get(params, "req") != Some(&Item::Boolean(true)) {
        return None;
    }
    if name == "@query-param" {
        // §2.2.8: names and values are decoded and encoded again; a repeated name has no
        // value of its own.
        let Some(Item::String(wanted)) = get(params, "name").filter(|_| params.len() == 2) else {
            return None;
        };
        let encode = |s: &str| utf8_percent_encode(s, EncodeSet::FormUrlencoded);
        let pairs = bb_url::form_urldecode(url.query().unwrap_or(""));
        let mut values = pairs.iter().filter(|(k, _)| encode(k) == *wanted).map(|(_, v)| encode(v));
        return values.next().filter(|_| values.next().is_none());
    }
    if params.len() != 1 {
        return None;
    }
    let path = || Some(url.pathname()).filter(|p| !p.is_empty()).unwrap_or_else(|| "/".into());
    match name {
        "@method" => Some(request.method.to_string()),
        "@target-uri" => Some(url.href_without_fragment()),
        "@authority" => Some(url.host_with_port()),
        "@scheme" => Some(url.scheme().to_string()),
        "@request-target" => Some(url.request_target()),
        "@path" => Some(path()),
        "@query" => Some(format!("?{}", url.query().unwrap_or(""))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example key of RFC 9421 §B.1.4, and another.
    const KEY: &str = "JrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=";
    const OTHER: &str = "xDnP380zcL4rJ76rXYjeHlfMyPZEOqpJYjsjEppbuXE=";
    const BODY: &str = "{\"hello\": \"world\"}";
    const HASH: &str = "sha-256=:X48E9qOokqqrvdts8nOJRJN3OWDUoyWxBf7kbu9DBPE=:";
    const SIGNATURE: &str =
        "s=:SbCdPUyjc0IBJjFbVRWs81ucEUcFz87b37nQ63d6kDW+/JvDmET6O5cSdwlddePvlwemLdaWFuY6pQGO+hrkAg==:";

    fn response(headers: &[(&str, &str)]) -> HttpResponse {
        HttpResponse {
            url: Url::parse("https://a.test/x").unwrap(),
            status: 200,
            status_text: String::new(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: BODY.into(),
            body_error: None,
            timing: None,
        }
    }

    fn check(r: &HttpResponse, keys: &[&str]) -> bool {
        verify(&Request { method: "GET", url: &r.url }, r, keys)
    }

    fn input(params: &str) -> String {
        format!("s=(\"unencoded-digest\";sf);keyid=\"{KEY}\"{params}")
    }

    #[test]
    fn digests() {
        assert!(check(&response(&[("Unencoded-Digest", HASH)]), &[]));
        let bad = HASH.replace("X4", "X5");
        assert!(!check(&response(&[("Unencoded-Digest", &bad)]), &[]));
        assert!(!check(&response(&[("Unencoded-Digest", "sha-512=token")]), &[]));
        // Algorithms that aren't known, and a header that doesn't parse.
        assert!(check(&response(&[("Unencoded-Digest", "md5=:aaaa:")]), &[]));
        assert!(check(&response(&[("Unencoded-Digest", "sha-256=(")]), &[]));
        let r = response(&[("Unencoded-Digest", &bad)]);
        assert!(verify(&Request { method: "HEAD", url: &r.url }, &r, &[]));
    }

    #[test]
    fn signatures() {
        let tagged = input(";tag=\"ed25519-integrity\"");
        let signed =
            [("Unencoded-Digest", HASH), ("Signature-Input", tagged.as_str()), ("Signature", SIGNATURE)];
        let r = response(&signed);
        assert!(check(&r, &[]) && check(&r, &[KEY]) && check(&r, &[OTHER, KEY]));
        assert!(!check(&r, &[OTHER]));
        // Without its signature, or the digest that it is of.
        assert!(check(&response(&signed[..2]), &[]) && !check(&response(&signed[..2]), &[KEY]));
        assert!(!check(&response(&signed[1..]), &[]));
        // Parameters are signed too: with others the signature isn't good, whoever asks.
        for params in [";tag=\"ed25519-integrity\";x", ";tag=\"ed25519-integrity\";expires=1"] {
            let tagged = input(params);
            let r = response(&[signed[0], ("Signature-Input", &tagged), signed[2]]);
            assert!(!check(&r, &[]), "{params}");
        }
        // One that isn't about integrity doesn't count.
        for params in ["", ";tag=\"other\"", ";tag=\"ed25519-integrity\";alg=\"ed25519\""] {
            let tagged = input(params);
            let r = response(&[signed[0], ("Signature-Input", &tagged), signed[2]]);
            assert!(check(&r, &[]) && !check(&r, &[KEY]), "{params}");
        }
    }

    #[test]
    fn the_signature_base() {
        let mut r = response(&[
            ("Unencoded-Digest", "sha-256=:AAAA:,x=1"),
            ("X-Two", " a "),
            ("x-two", "b"),
            ("Priority", "u=1, i"),
        ]);
        r.status = 201;
        let url = Url::parse("https://A.test:443/p%20q?a=%c3%bc+1&b=2&b=3#f").unwrap();
        let base = |components: &str| {
            let d = crate::structured::parse_dictionary(&format!("s=({components});tag=\"t\"")).unwrap();
            let Member::InnerList(components, params) = &d[0].1 else { panic!() };
            signature_base(&Request { method: "GET", url: &url }, &r, components, params)
        };
        let components = "\"unencoded-digest\";sf \"x-two\" \"x-two\";bs \"priority\";key=\"i\" \"@status\" \
            \"@method\";req \"@authority\";req \"@scheme\";req \"@path\";req \"@query\";req \
            \"@query-param\";req;name=\"a\" \"@request-target\";req \"@target-uri\";req";
        assert_eq!(
            base(components).unwrap().lines().collect::<Vec<_>>(),
            [
                "\"unencoded-digest\";sf: sha-256=:AAAA:, x=1",
                "\"x-two\": a, b",
                "\"x-two\";bs: :YQ==:, :Yg==:",
                "\"priority\";key=\"i\": ?1",
                "\"@status\": 201",
                "\"@method\";req: GET",
                "\"@authority\";req: a.test",
                "\"@scheme\";req: https",
                "\"@path\";req: /p%20q",
                "\"@query\";req: ?a=%c3%bc+1&b=2&b=3",
                "\"@query-param\";req;name=\"a\": %C3%BC%201",
                "\"@request-target\";req: /p%20q?a=%c3%bc+1&b=2&b=3",
                "\"@target-uri\";req: https://a.test/p%20q?a=%c3%bc+1&b=2&b=3",
                &format!("\"@signature-params\": ({components});tag=\"t\""),
            ]
        );
        for bad in [
            "\"missing\"",
            "\"X-Two\"",
            "\"x-two\" \"x-two\"",
            "\"x-two\";sf",
            "\"x-two\";req",
            "\"@path\"",
            "\"@status\";req",
            "\"@query-param\";req;name=\"b\"",
            "\"@query-param\";req",
            "\"@other\";req",
            "token",
        ] {
            assert_eq!(base(bad), None, "{bad}");
        }
    }

    #[test]
    fn accept_signature_names_the_keys() {
        assert_eq!(accept_signature(&[]), None);
        assert_eq!(
            accept_signature(&[KEY, "b"]).unwrap(),
            format!(
                "sig0=(\"unencoded-digest\";sf);keyid=\"{KEY}\";tag=\"ed25519-integrity\", \
                 sig1=(\"unencoded-digest\";sf);keyid=\"b\";tag=\"ed25519-integrity\""
            )
        );
    }
}

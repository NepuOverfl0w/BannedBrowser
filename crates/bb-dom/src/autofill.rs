//! The autofill processing model (HTML §4.10.18.7.2): what an input, select or textarea's
//! `autocomplete` attribute means, for the `autocomplete` IDL attribute.

use crate::{Document, InputType, NodeId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Off,
    Automatic,
    Normal,
    Contact,
    Credential,
}

/// HTML §4.10.18.7.2 "determine a field's category": the token's category and the most
/// tokens an attribute with it as its field may have.
fn category(token: &str) -> Option<(Category, usize)> {
    const NORMAL: &[&str] = &[
        "name",
        "honorific-prefix",
        "given-name",
        "additional-name",
        "family-name",
        "honorific-suffix",
        "nickname",
        "organization-title",
        "username",
        "new-password",
        "current-password",
        "one-time-code",
        "organization",
        "street-address",
        "address-line1",
        "address-line2",
        "address-line3",
        "address-level4",
        "address-level3",
        "address-level2",
        "address-level1",
        "country",
        "country-name",
        "postal-code",
        "cc-name",
        "cc-given-name",
        "cc-additional-name",
        "cc-family-name",
        "cc-number",
        "cc-exp",
        "cc-exp-month",
        "cc-exp-year",
        "cc-csc",
        "cc-type",
        "transaction-currency",
        "transaction-amount",
        "language",
        "bday",
        "bday-day",
        "bday-month",
        "bday-year",
        "sex",
        "url",
        "photo",
    ];
    const CONTACT: &[&str] = &[
        "tel",
        "tel-country-code",
        "tel-national",
        "tel-area-code",
        "tel-local",
        "tel-local-prefix",
        "tel-local-suffix",
        "tel-extension",
        "email",
        "impp",
    ];
    let t = token.to_ascii_lowercase();
    Some(match t.as_str() {
        "off" => (Category::Off, 1),
        "on" => (Category::Automatic, 1),
        "webauthn" => (Category::Credential, 5),
        _ if NORMAL.contains(&t.as_str()) => (Category::Normal, 3),
        _ if CONTACT.contains(&t.as_str()) => (Category::Contact, 4),
        _ => return None,
    })
}

impl Document {
    /// HTML §4.10.18.7.2: element `el`'s IDL-exposed autofill value ("" by default).
    pub fn autofill_idl_value(&self, el: NodeId) -> String {
        // An input in the Hidden state wears the autofill anchor mantle.
        let anchor = self.is_html(el, "input") && self.input_type(el) == InputType::Hidden;
        let Some(attr) = self.attr(el, "autocomplete") else { return String::new() };
        // Steps 2–3.
        let tokens: Vec<&str> =
            attr.split([' ', '\t', '\n', '\x0C', '\r']).filter(|t| !t.is_empty()).collect();
        let Some(mut index) = tokens.len().checked_sub(1) else { return String::new() };
        // Steps 5–8.
        let Some((mut cat, mut max)) = category(tokens[index]) else { return String::new() };
        if tokens.len() > max {
            return String::new();
        }
        match cat {
            Category::Off | Category::Automatic if anchor => return String::new(),
            Category::Off => return "off".into(),
            Category::Automatic => return "on".into(),
            _ => {}
        }
        // Step 12.
        let mut value = tokens[index].to_ascii_lowercase();
        // Step 13: a credential's field is the token before "webauthn".
        if cat == Category::Credential {
            if index == 0 {
                return value;
            }
            index -= 1;
            let Some(next) = category(tokens[index]) else { return String::new() };
            (cat, max) = next;
            if !matches!(cat, Category::Normal | Category::Contact) || index > max - 1 {
                return String::new();
            }
            value = format!("{} {value}", tokens[index].to_ascii_lowercase());
        }
        // Steps 14–15.
        if index == 0 {
            return value;
        }
        index -= 1;
        // Step 16: a contact field's contact type.
        let lower = |i: usize| tokens[i].to_ascii_lowercase();
        if cat == Category::Contact
            && matches!(lower(index).as_str(), "home" | "work" | "mobile" | "fax" | "pager")
        {
            value = format!("{} {value}", lower(index));
            if index == 0 {
                return value;
            }
            index -= 1;
        }
        // Step 17: the mode.
        if matches!(lower(index).as_str(), "shipping" | "billing") {
            value = format!("{} {value}", lower(index));
            if index == 0 {
                return value;
            }
            index -= 1;
        }
        // Steps 18–19: one token may remain; a section ("section-…") is kept.
        if index != 0 {
            return String::new();
        }
        if lower(index).starts_with("section-") {
            value = format!("{} {value}", lower(index));
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use crate::{Document, Namespace};

    #[test]
    fn idl_values() {
        let mut d = Document::new();
        let t = d.create_element(Namespace::Html, "textarea", Vec::new());
        let mut check = |v: &str, want: &str| {
            d.set_attr(t, "autocomplete", v);
            assert_eq!(d.autofill_idl_value(t), want, "{v:?}");
        };
        check(" HOME\ntel", "home tel");
        check("  section-FOO  bday", "section-foo bday");
        check("  section-LOGIN  shipping work tel webauthn ", "section-login shipping work tel webauthn");
        check("\tusername webauthn", "username webauthn");
        check("foo section-bar billing work tel", "");
        check("call-sign", "");
        check("foo name", "name");
        check("OFF", "off");
        check("  \n", "");
    }
}

//! His Google Contacts through the People API: names, nicknames, company,
//! addresses, numbers and birthdays. Only reads.

use crate::contacts::{Birthday, Found, Person};
use crate::google::auth::GoogleAuth;
use serde_json::Value;
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "https://people.googleapis.com/v1";
/// Where an address read here came from.
pub const FROM_GOOGLE: &str = "Google Contacts";
/// Pages of 1000 read at most.
const MAX_PAGES: usize = 3;

/// One person out of a People API `person`.
pub fn person_of(v: &Value) -> Person {
    let first = |k: &str| v.get(k).and_then(Value::as_array).and_then(|a| a.first());
    let s =
        |o: Option<&Value>, k: &str| o.and_then(|x| x.get(k)).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let name = first("names");
    let all = |k: &str, field: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get(field).and_then(Value::as_str))
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let found = |t: &String| Found { value: t.clone(), source: FROM_GOOGLE.to_string() };
    let birthday = v.get("birthdays").and_then(Value::as_array).and_then(|a| {
        a.iter().find_map(|b| {
            let d = b.get("date")?;
            let month = d.get("month").and_then(Value::as_u64)? as u32;
            let day = d.get("day").and_then(Value::as_u64)? as u32;
            let year = d.get("year").and_then(Value::as_i64).map(|y| y as i32).filter(|y| *y > 0);
            Birthday::new(year, month, day)
        })
    });
    Person {
        name: s(name, "displayName"),
        names: [s(name, "familyName"), s(name, "givenName")].into_iter().filter(|x| !x.is_empty()).collect(),
        nicknames: all("nicknames", "value"),
        org: s(first("organizations"), "name"),
        emails: all("emailAddresses", "value").iter().filter(|e| e.contains('@')).map(found).collect(),
        phones: all("phoneNumbers", "value").iter().map(found).collect(),
        birthday,
        ..Person::default()
    }
}

/// Everyone in his Google Contacts with a name. The HTTP status comes back
/// when Google refused, so a missing permission can be told plainly.
pub async fn connections(auth: &GoogleAuth, base_url: &str) -> Result<Result<Vec<Person>, (u16, Value)>, String> {
    let base = base_url.trim_end_matches('/');
    let mut out = Vec::new();
    let mut token = String::new();
    for _ in 0..MAX_PAGES {
        let mut url = format!(
            "{base}/people/me/connections?pageSize=1000&personFields=names,nicknames,emailAddresses,phoneNumbers,birthdays,organizations"
        );
        if !token.is_empty() {
            url.push_str(&format!(
                "&pageToken={}",
                url::form_urlencoded::byte_serialize(token.as_bytes()).collect::<String>()
            ));
        }
        let (status, body) = auth.call("GET", &url, None, Duration::from_secs(15)).await?;
        if !(200..300).contains(&status) {
            return Ok(Err((status, body)));
        }
        for c in body.get("connections").and_then(Value::as_array).into_iter().flatten() {
            let p = person_of(c);
            if !p.name.is_empty() {
                out.push(p);
            }
        }
        token = body.get("nextPageToken").and_then(Value::as_str).unwrap_or("").to_string();
        if token.is_empty() {
            break;
        }
    }
    Ok(Ok(out))
}

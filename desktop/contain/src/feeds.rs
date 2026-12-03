//! What a job's package tools read to reach its private feeds.
//!
//! A feed is served by the app on the job's gateway ([`FEED_PORT`], one
//! path per feed: `http://chappa-gateway:3129/<feed>/…`); the app adds the
//! feed's token there. The files written here point the tools at it and
//! hold no secret: there is none inside the job to hold.
//!
//! - `nuget.config`: every feed as a source (`<feed>/index.json`, a NuGet
//!   v3 index under the feed's base), and nuget.org when the registry list
//!   reaches it. Plain http to the gateway only, so the source allows it;
//! - `npmrc`: every feed as the registry of the scope of its name
//!   (`@<feed>:registry=…`); a job that takes a feed as its whole registry
//!   sets `npm_config_registry` to `$CHAPPA_FEED_<NAME>` itself;
//! - variables: `CHAPPA_FEEDS` (this folder), `CHAPPA_FEED_<NAME>` (each
//!   feed's address), `NPM_CONFIG_USERCONFIG` (the npmrc).

use crate::plan::GATEWAY_HOST;

/// The gateway port the app serves a job's feeds on.
pub const FEED_PORT: u16 = 3129;
/// Where the files are mounted in a Linux job, read-only.
pub const FEEDS_AT: &str = "/chappa/feeds";
/// The public NuGet index, listed when the registry list reaches it.
pub const NUGET_ORG: &str = "https://api.nuget.org/v3/index.json";

/// The address of `feed` inside the job (no trailing slash).
pub fn feed_url(feed: &str) -> String {
    format!("http://{GATEWAY_HOST}:{FEED_PORT}/{feed}")
}

/// The variable holding `feed`'s address.
pub fn feed_var(feed: &str) -> String {
    let name: String = feed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("CHAPPA_FEED_{name}")
}

fn xml_attr(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The files (name, text) for `feeds`; `nuget_org`: the registry list
/// reaches nuget.org.
pub fn files(feeds: &[String], nuget_org: bool) -> Vec<(&'static str, String)> {
    let mut nuget = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <packageSources>\n    <clear />\n",
    );
    if nuget_org {
        nuget.push_str(&format!(
            "    <add key=\"nuget.org\" value=\"{NUGET_ORG}\" protocolVersion=\"3\" />\n"
        ));
    }
    for f in feeds {
        nuget.push_str(&format!(
            "    <add key=\"{}\" value=\"{}/index.json\" protocolVersion=\"3\" allowInsecureConnections=\"true\" />\n",
            xml_attr(f),
            xml_attr(&feed_url(f))
        ));
    }
    nuget.push_str("  </packageSources>\n</configuration>\n");
    let npmrc: String = feeds
        .iter()
        .map(|f| format!("@{f}:registry={}/\n", feed_url(f)))
        .collect();
    vec![("nuget.config", nuget), ("npmrc", npmrc)]
}

/// The variables a job with `feeds` gets.
pub fn env(feeds: &[String]) -> Vec<(String, String)> {
    let mut v = vec![
        ("CHAPPA_FEEDS".to_owned(), FEEDS_AT.to_owned()),
        (
            "NPM_CONFIG_USERCONFIG".to_owned(),
            format!("{FEEDS_AT}/npmrc"),
        ),
    ];
    for f in feeds {
        v.push((feed_var(f), feed_url(f)));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_files_point_at_the_gateway_and_hold_no_secret() {
        let feeds = vec!["corp-nuget".to_owned()];
        let f = files(&feeds, true);
        let nuget = &f[0].1;
        assert!(nuget.contains(
            "key=\"corp-nuget\" value=\"http://chappa-gateway:3129/corp-nuget/index.json\""
        ));
        assert!(nuget.contains(NUGET_ORG));
        assert!(nuget.contains("<clear />"));
        assert!(!nuget.to_ascii_lowercase().contains("password"));
        assert!(!files(&feeds, false)[0].1.contains(NUGET_ORG));
        assert_eq!(
            f[1].1,
            "@corp-nuget:registry=http://chappa-gateway:3129/corp-nuget/\n"
        );
        let e = env(&feeds);
        assert!(e.contains(&(
            "CHAPPA_FEED_CORP_NUGET".into(),
            "http://chappa-gateway:3129/corp-nuget".into()
        )));
    }
}

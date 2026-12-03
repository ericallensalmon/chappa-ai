//! The name a source is shown by.
//!
//! A source's label is free text from its own manifest, and the manifest
//! can change it without asking again. A source that names itself like
//! another one ("Tracker", or "Trаcker" with a Cyrillic `а`) would read, on
//! every chip and dialog that says "from <label>", as that other source.
//! So wherever two sources' labels look alike, or a label mixes look-alike
//! scripts, the name shown carries what tells it apart: the manifest's id,
//! then where the source runs.

use stack_core::glyphs::{look_alike_key, mixed_scripts};

/// What tells one source's name apart from another's.
#[derive(Debug, Clone)]
pub struct LabelParts<'a> {
    /// The manifest's label (or the command / address before one arrived).
    pub label: &'a str,
    /// The manifest's `source.id`, once it arrived.
    pub manifest_id: Option<&'a str>,
    /// Where it runs: the project folder and command, or the address.
    pub place: String,
}

/// The names to show for `entries`, in their order. A label no other entry
/// looks like, in one script, is shown as is; otherwise the manifest id is
/// added (`Tracker (tracker)`), then the place (`Tracker (tracker · app:
/// status)`), and if even that reads the same the entry's position.
pub fn display_labels(entries: &[LabelParts<'_>]) -> Vec<String> {
    let keys: Vec<String> = entries.iter().map(|e| look_alike_key(e.label)).collect();
    let mut shown: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let collides = keys
                .iter()
                .enumerate()
                .any(|(j, k)| j != i && *k == keys[i]);
            if collides || !mixed_scripts(e.label).is_empty() {
                format!("{} ({})", e.label, e.manifest_id.unwrap_or(&e.place))
            } else {
                e.label.to_owned()
            }
        })
        .collect();
    let clashes = |shown: &[String], i: usize| {
        let k = look_alike_key(&shown[i]);
        shown
            .iter()
            .enumerate()
            .any(|(j, s)| j != i && look_alike_key(s) == k)
    };
    let second: Vec<bool> = (0..shown.len()).map(|i| clashes(&shown, i)).collect();
    for (i, e) in entries.iter().enumerate() {
        if second[i] {
            shown[i] = match e.manifest_id {
                Some(id) => format!("{} ({id} · {})", e.label, e.place),
                None => format!("{} ({})", e.label, e.place),
            };
        }
    }
    let third: Vec<bool> = (0..shown.len()).map(|i| clashes(&shown, i)).collect();
    for (i, s) in shown.iter_mut().enumerate() {
        if third[i] {
            s.push_str(&format!(" #{}", i + 1));
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(label: &'a str, id: Option<&'a str>, place: &str) -> LabelParts<'a> {
        LabelParts {
            label,
            manifest_id: id,
            place: place.to_owned(),
        }
    }

    /// Two sources whose labels look the same are never shown by the same
    /// name: the second "Tracker" (or a look-alike spelling of it) carries
    /// its manifest id, then its place, so "from Tracker" always means one
    /// source.
    #[test]
    fn sources_whose_labels_look_alike_are_shown_apart() {
        let shown = display_labels(&[
            parts("Tracker", Some("tracker"), "app: status"),
            parts("Builds", Some("ci"), "app: ci"),
            parts("Trаcker", Some("evil"), "other: x"),
        ]);
        assert_eq!(shown[0], "Tracker (tracker)");
        assert_eq!(shown[1], "Builds", "a label nobody shares stays as is");
        assert_eq!(shown[2], "Trаcker (evil)");

        // Same manifest id twice (one source launched by two projects):
        // the place tells them apart.
        let shown = display_labels(&[
            parts("Tracker", Some("tracker"), "app: status"),
            parts("tracker", Some("tracker"), "lib: status"),
        ]);
        assert_eq!(shown[0], "Tracker (tracker · app: status)");
        assert_eq!(shown[1], "tracker (tracker · lib: status)");

        // A source claiming another's id and place still differs by position.
        let shown = display_labels(&[parts("T", Some("t"), "p"), parts("T", Some("t"), "p")]);
        assert_ne!(shown[0], shown[1]);
    }

    /// A label mixing look-alike scripts is flagged by its id even when no
    /// other source is listed yet.
    #[test]
    fn a_mixed_script_label_shows_its_manifest_id() {
        assert_eq!(
            display_labels(&[parts("Gіthub", Some("gh"), "x")]),
            vec!["Gіthub (gh)".to_owned()]
        );
        assert_eq!(
            display_labels(&[parts("GitHub", Some("gh"), "x")]),
            vec!["GitHub".to_owned()]
        );
        // Before the manifest arrived, the place stands in for the id.
        assert_eq!(
            display_labels(&[parts("Trаcker", None, "app: status")]),
            vec!["Trаcker (app: status)".to_owned()]
        );
    }
}

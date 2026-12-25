//! Choosing a file for another app (Android): what the asking app takes, as filters of the
//! query line, so that the list starts with the files that would do. The filters are the
//! query line's own tokens, which the person can take off; whether a file is one the app
//! takes is checked again as it is handed over (`PickActivity.java`).

/// The filter words for the MIME types an app asks for (`image/*`, `application/pdf`); empty
/// when it takes anything, or a mix that no one filter says.
pub fn filter(types: &[String]) -> String {
    let types: Vec<String> = types
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let [first, rest @ ..] = &types[..] else {
        return String::new();
    };
    if types.iter().all(|t| t.starts_with("image/")) {
        // One format, as the only one asked for: `image/svg+xml` finds no photo.
        return match (first.as_str(), rest) {
            ("image/svg+xml", []) => "ext:svg",
            ("image/gif", []) => "ext:gif",
            ("image/png", []) => "ext:png",
            _ => "type:image",
        }
        .into();
    }
    let Some(ext) = extension(first) else {
        return String::new();
    };
    if types.iter().all(|t| extension(t) == Some(ext)) {
        return format!("ext:{ext}");
    }
    // Several formats, documents all of them. Zip files are not, for the type tabs.
    if types
        .iter()
        .all(|t| extension(t).is_some_and(|e| e != "zip"))
    {
        return "type:doc".into();
    }
    String::new()
}

/// The one extension files of a type have. Not the types whose files have several
/// (`text/plain`, `audio/mpeg`): `ext:` takes one, and would hide the others.
fn extension(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/pdf" => "pdf",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/zip" | "application/x-zip-compressed" => "zip",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(types: &[&str]) -> String {
        filter(&types.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn what_an_app_takes_becomes_the_filter_that_says_it() {
        assert_eq!(of(&["image/*"]), "type:image");
        assert_eq!(of(&["image/jpeg", "image/png"]), "type:image");
        assert_eq!(of(&["image/svg+xml"]), "ext:svg");
        assert_eq!(of(&["Application/PDF"]), "ext:pdf");
        assert_eq!(
            of(&["application/zip", "application/x-zip-compressed"]),
            "ext:zip"
        );
        assert_eq!(of(&["application/pdf", "application/msword"]), "type:doc");
    }

    #[test]
    fn a_mix_or_anything_has_no_filter_rather_than_one_that_hides_files() {
        assert_eq!(of(&[]), "");
        assert_eq!(of(&["*/*"]), "");
        assert_eq!(of(&["image/*", "video/*"]), "");
        assert_eq!(of(&["application/pdf", "image/*"]), "");
        assert_eq!(of(&["application/pdf", "application/zip"]), "");
        assert_eq!(of(&["text/plain"]), "");
    }

    /// Every filter is one the query language reads, and the documents it stands for are in
    /// the documents tab.
    #[test]
    fn the_filters_parse_and_find_the_formats() {
        for t in ["image/*", "application/pdf", "application/zip", "image/gif"] {
            engine::parse(&of(&[t]), 0).unwrap();
        }
        for e in ["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx"] {
            let t = engine::FileType::of(false, e.as_bytes());
            assert_eq!(t, engine::FileType::Documents, "{e}");
        }
    }
}

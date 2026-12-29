//! The settings a saved index was walked under, as the key that its mark and its last full
//! listing of the shares are kept with.

use crate::journal;
use crate::list::Rules;
use std::collections::HashSet;
use std::path::PathBuf;

/// The key of the settings that decide what a walk keeps (`FullListing::settings`, and the
/// journal's marks): what changes no walk (`IndexSettings::walk_part`) is left out, and the
/// roots are too, since a journal mark and the share clocks are per root.
///
/// It is the key builds since the full listing took of the same walk, so that neither
/// the last full listing of the shares nor the journal mark is lost when places came in (0.4.0
/// keyed the journal by every setting, and had no full listing): a hash of the `Debug` form
/// of the settings as they were before places (`skip_paths` for the places marked Leave out,
/// in their order), and only when there are any, then the places that settings could not
/// say: the ones marked Index inside a left-out place, and the shares left out because no
/// place chose them. A share mounted under a root that is chosen, as the upgrade chooses each
/// one under home, is walked as earlier releases walked it, and adds nothing.
pub(super) fn settings_key(
    settings: &crate::settings::IndexSettings,
    skip: &[PathBuf],
    rules: &Rules,
) -> u64 {
    let walk = settings.walk_part();
    // Named and laid out as the settings were, which its `Debug` form spells out.
    #[derive(Debug)]
    #[allow(dead_code)]
    struct IndexSettings<'a> {
        skip_names: &'a Vec<String>,
        skip_paths: Vec<&'a PathBuf>,
        skip_system: bool,
        skip_hidden: bool,
        show_unreadable: bool,
        attributes: &'a crate::settings::Attributes,
        share_rescan_hours: u32,
        background: &'a crate::settings::Background,
    }
    let legacy = IndexSettings {
        skip_names: &walk.skip_names,
        skip_paths: walk
            .places
            .iter()
            .filter(|p| !p.index)
            .map(|p| &p.path)
            .collect(),
        skip_system: walk.skip_system,
        skip_hidden: walk.skip_hidden,
        show_unreadable: walk.show_unreadable,
        attributes: &walk.attributes,
        share_rescan_hours: walk.share_rescan_hours,
        background: &walk.background,
    };
    let before = (
        &legacy,
        skip,
        crate::settings::SYSTEM_NAMES,
        crate::settings::SHARE_COPY_NAMES,
    );
    // On Android `skip_system` also leaves out the media store's trash and pending files
    // (`is_media_store_temp`): a key of its own there, the same key everywhere else.
    #[cfg(target_os = "android")]
    let before = (before, "media store temp");
    let sorted = |set: &HashSet<PathBuf>| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = set.iter().cloned().collect();
        v.sort();
        v
    };
    let (opened, implied) = (sorted(&rules.opened), sorted(&rules.implied));
    if opened.is_empty() && implied.is_empty() {
        journal::settings_hash(&before)
    } else {
        journal::settings_hash(&(before, opened, implied))
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::settings::IndexSettings;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::FullListing;

    /// Settings that change no walk (how often shares are rescanned, how politely walks run)
    /// keep the settings key: changing them alone keeps the saved full listing, so the next
    /// start still skips unchanged share folders (and on Windows still reads the journal).
    /// Settings that change what a listing keeps change it.
    #[test]
    fn settings_that_change_no_walk_keep_the_full_listing() {
        let d = testkit::TempDir::new();
        let roots = [d.path().to_path_buf()];
        let opt = WatchOptions::default();
        let key = Watcher::new(&roots, &opt).unwrap().settings_key;
        let full = FullListing {
            began: oskit::now(),
            settings: key,
        };
        let mut other = opt.clone();
        other.walk.settings.share_rescan_hours = 168;
        other.walk.settings.background.low_priority = !opt.walk.settings.background.low_priority;
        other.walk.settings.background.wait_for_idle = !opt.walk.settings.background.wait_for_idle;
        assert!(other.walk.settings.same_walk(&opt.walk.settings));
        let mut w = Watcher::new(&roots, &other).unwrap();
        assert_eq!(w.settings_key, key);
        w.set_full_listing(Some(full));
        assert_eq!(w.full_listing(), Some(full));
        let mut hidden = opt.clone();
        hidden.walk.settings.skip_hidden = !opt.walk.settings.skip_hidden;
        assert_ne!(Watcher::new(&roots, &hidden).unwrap().settings_key, key);
    }

    /// The key of settings as builds before places saved them is the key those builds took
    /// (computed by their code): an upgrade keeps the full listing of the shares
    /// and the journal mark. Places those settings could not say make another key.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_settings_key_is_the_one_earlier_releases_took() {
        use crate::settings::{Attributes, Place};
        let s = IndexSettings {
            places: vec![
                Place::index("/a"),
                Place::leave_out("/a/x"),
                Place::index("/c"),
                Place::leave_out("/b"),
            ],
            share_rescan_hours: 3,
            attributes: Attributes::NONE,
            ..IndexSettings::default()
        };
        let skip = [PathBuf::from("/store")];
        let rules = |s: &IndexSettings, roots: &[PathBuf]| {
            let mut r = Rules::new(&skip, s);
            r.scope(roots, &s.places);
            r
        };
        let roots = [PathBuf::from("/a"), PathBuf::from("/c")];
        let key = settings_key(&s, &skip, &rules(&s, &roots));
        assert_eq!(key, 0xe5a99e003f15a6a1);
        // What was the default then.
        let d = IndexSettings {
            attributes: Attributes::NONE,
            ..IndexSettings::default()
        };
        assert_eq!(
            settings_key(&d, &[], &Rules::new(&[], &d)),
            0xbf9bfcf85e3cdc35
        );
        // Re-including a folder inside a left-out one walks differently.
        let mut more = s.clone();
        more.places.push(Place::index("/a/x/y"));
        assert_ne!(settings_key(&more, &skip, &rules(&more, &roots)), key);
    }
}

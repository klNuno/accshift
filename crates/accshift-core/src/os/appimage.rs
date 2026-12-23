//! The environment of a Linux AppImage, taken off what accshift starts.
//!
//! AppRun puts the image's libraries, programs and data ahead of the
//! system's in the path lists. A child inherits them: Steam and its games
//! would load a library of the image instead of their own.

type Bytes = Vec<u8>;

/// Set by the AppImage runtime, meaningless outside the image.
const RUNTIME_VARS: [&[u8]; 4] = [b"APPDIR", b"APPIMAGE", b"ARGV0", b"OWD"];

/// What to change in `env` for a child to see the session's environment:
/// each name with its new value, or `None` to remove it. Empty outside an
/// AppImage.
pub(super) fn changes_outside_image(env: &[(Bytes, Bytes)]) -> Vec<(Bytes, Option<Bytes>)> {
    let image = env
        .iter()
        .find(|(name, _)| name == b"APPDIR")
        .map(|(_, folder)| folder.strip_suffix(b"/").unwrap_or(folder))
        .filter(|folder| !folder.is_empty());
    let Some(image) = image else {
        return Vec::new();
    };
    let in_image = |entry: &[u8]| {
        entry
            .strip_prefix(image)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
    };
    let mut changes = Vec::new();
    for (name, value) in env {
        if RUNTIME_VARS.contains(&name.as_slice()) {
            changes.push((name.clone(), None));
            continue;
        }
        // Every variable is read as a path list: a single path is a list of
        // one, so GTK_PATH and the like need no list of names here.
        let entries = value.split(|byte| *byte == b':');
        let kept: Vec<&[u8]> = entries.clone().filter(|entry| !in_image(entry)).collect();
        if kept.len() == entries.count() {
            continue;
        }
        // AppRun ends a list the session never set with an empty entry.
        let set_by_session = kept.iter().any(|entry| !entry.is_empty());
        changes.push((name.clone(), set_by_session.then(|| kept.join(&b':'))));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::changes_outside_image;
    use std::collections::BTreeMap;

    /// The environment a child gets from `env`.
    fn child_env(env: &[(&str, &str)]) -> BTreeMap<String, String> {
        let bytes: Vec<_> = env
            .iter()
            .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
            .collect();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        let mut child: BTreeMap<String, String> = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        for (name, value) in changes_outside_image(&bytes) {
            match value {
                Some(value) => child.insert(text(name), text(value)),
                None => child.remove(&text(name)),
            };
        }
        child
    }

    fn map(env: &[(&str, &str)]) -> BTreeMap<String, String> {
        env.iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    // Regression: Steam started from the AppImage loaded the image's
    // libraries through the LD_LIBRARY_PATH AppRun sets.
    #[test]
    fn a_child_gets_nothing_of_the_image() {
        let child = child_env(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("APPIMAGE", "/home/a/Accshift.AppImage"),
            ("ARGV0", "./Accshift.AppImage"),
            ("OWD", "/home/a"),
            (
                "LD_LIBRARY_PATH",
                "/tmp/.mount_x/usr/lib/:/opt/b/lib:/tmp/.mount_x/lib64/:/opt/a/lib",
            ),
            ("PATH", "/tmp/.mount_x/usr/bin/:/usr/local/bin:/usr/bin"),
            (
                "XDG_DATA_DIRS",
                "/tmp/.mount_x/usr/share/:/usr/local/share:/usr/share",
            ),
            ("GTK_PATH", "/tmp/.mount_x/usr/lib/gtk-3.0"),
            (
                "GDK_PIXBUF_MODULE_FILE",
                "/tmp/.mount_x/usr/lib/gdk-pixbuf-2.0/loaders.cache",
            ),
            ("GIO_EXTRA_MODULES", "/tmp/.mount_x/usr/lib/gio/modules"),
            (
                "GSETTINGS_SCHEMA_DIR",
                "/tmp/.mount_x/usr/share/glib-2.0/schemas/:",
            ),
            ("HOME", "/home/a"),
            ("DISPLAY", ":0"),
        ]);
        assert_eq!(
            child,
            map(&[
                ("LD_LIBRARY_PATH", "/opt/b/lib:/opt/a/lib"),
                ("PATH", "/usr/local/bin:/usr/bin"),
                ("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
                ("HOME", "/home/a"),
                ("DISPLAY", ":0"),
            ])
        );
    }

    // AppRun appends the session's value after a colon, even when it had
    // none. An empty entry left alone would mean the current directory.
    #[test]
    fn a_list_the_session_never_set_is_removed() {
        let child = child_env(&[
            ("APPDIR", "/tmp/.mount_x/"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib/:"),
            ("XDG_DATA_DIRS", "/tmp/.mount_x/usr/share/:"),
        ]);
        assert_eq!(child, BTreeMap::new());
    }

    #[test]
    fn a_folder_that_only_starts_like_the_image_is_kept() {
        let child = child_env(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("PATH", "/tmp/.mount_xyz/bin:/usr/bin"),
        ]);
        assert_eq!(child, map(&[("PATH", "/tmp/.mount_xyz/bin:/usr/bin")]));
    }

    #[test]
    fn nothing_changes_outside_an_image() {
        for env in [
            &[("PATH", "/usr/bin::/bin"), ("ARGV0", "zsh")][..],
            &[("APPDIR", ""), ("PATH", "/usr/bin")],
            &[("APPDIR", "/"), ("PATH", "/usr/bin")],
        ] {
            assert_eq!(child_env(env), map(env));
        }
    }
}

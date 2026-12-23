//! Turning [`PathTemplate`]s into real paths, and refusing anything that lands
//! outside the descriptor's declared roots.
//!
//! The sandbox is enforced here rather than at the call sites, so a step added
//! to the engine later cannot forget it: the engine has no other way to obtain
//! a path.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::error::{PlatformError, PlatformErrorKind};

use super::schema::{PathTemplate, Roots, DOCUMENTS, INSTALL_DIR};

/// The values a template can be resolved against.
///
/// The environment is captured once per resolver rather than read per lookup,
/// so a switch cannot see two different values for the same variable, and so
/// tests can run against a fabricated environment on any OS.
#[derive(Debug, Clone, Default)]
pub struct PathResolver {
    env: HashMap<String, String>,
    install_dir: Option<PathBuf>,
    /// Whether this is the machine itself, to be asked for its folders.
    real: bool,
}

impl PathResolver {
    /// Resolver reading this process's environment.
    pub fn from_process_env() -> Self {
        Self {
            env: std::env::vars().collect(),
            install_dir: None,
            real: true,
        }
    }

    /// Resolver over a fabricated environment, for tests and for dry runs on
    /// a machine that has no launcher installed.
    pub fn from_env<K, V>(vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            env: vars
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            install_dir: None,
            real: false,
        }
    }

    /// Attaches the directory holding the launcher binary, which templates
    /// reach through `${installDir}`.
    pub fn with_install_dir(mut self, install_dir: impl Into<PathBuf>) -> Self {
        self.install_dir = Some(install_dir.into());
        self
    }

    pub fn install_dir(&self) -> Option<&Path> {
        self.install_dir.as_deref()
    }

    fn lookup(&self, name: &str) -> Option<String> {
        if name == INSTALL_DIR {
            // A binary at a drive or filesystem root trims to `C:` or ``:
            // as a root that would hand the whole drive to the sandbox.
            return self
                .install_dir
                .as_ref()
                .filter(|dir| has_folder(dir))
                .map(|dir| dir.to_string_lossy().into_owned());
        }
        if self.real && cfg!(windows) && name.eq_ignore_ascii_case(DOCUMENTS) {
            // No variable holds it: the user or OneDrive may have moved it.
            return dirs::document_dir().and_then(|dir| dir.into_os_string().into_string().ok());
        }
        // An empty variable counts as unset, as the XDG spec says for its
        // own: expanding it would put the path at the filesystem root.
        let set = |value: &&String| !value.trim().is_empty();
        // Windows environment variable names are case-insensitive, and
        // descriptors are written with the casing Microsoft documents
        // (`LOCALAPPDATA`, `ProgramFiles(x86)`). Falling back to a folded
        // lookup keeps a descriptor working on a machine whose variables are
        // spelled differently.
        self.env
            .get(name)
            .filter(set)
            .or_else(|| {
                self.env
                    .iter()
                    .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value)
                    .find(set)
            })
            .cloned()
            .or_else(|| self.xdg_default(name))
    }

    /// Many Linux sessions never export the XDG base directories, and every
    /// program then uses the defaults the spec names under `$HOME`. A
    /// descriptor rooted at `${XDG_CONFIG_HOME}` must land in the same place
    /// the launcher does, not fail.
    fn xdg_default(&self, name: &str) -> Option<String> {
        let under_home = match name {
            "XDG_CONFIG_HOME" => ".config",
            "XDG_CACHE_HOME" => ".cache",
            "XDG_DATA_HOME" => ".local/share",
            "XDG_STATE_HOME" => ".local/state",
            _ => return None,
        };
        let home = self.env.get("HOME").filter(|home| !home.is_empty())?;
        Some(format!("{}/{under_home}", home.trim_end_matches('/')))
    }

    /// Expands the placeholders and normalises the separators.
    ///
    /// A missing variable is an error rather than an empty expansion: an
    /// empty expansion would silently produce a path at the filesystem root.
    pub fn resolve(&self, template: &PathTemplate) -> Result<PathBuf, PlatformError> {
        let raw = template.as_str();
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;

        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after.find('}').ok_or_else(|| {
                PlatformError::other(format!("Unterminated placeholder in path `{raw}`"))
            })?;
            let name = &after[..end];
            let value = self.lookup(name).ok_or_else(|| {
                PlatformError::new(
                    PlatformErrorKind::Io,
                    if name == INSTALL_DIR {
                        "The install directory is not known yet".to_string()
                    } else {
                        format!("{name} is not available on this system")
                    },
                )
            })?;
            out.push_str(value.trim_end_matches(['/', '\\']));
            rest = &after[end + 1..];
        }
        out.push_str(rest);

        Ok(PathBuf::from(normalise_separators(&out)))
    }
}

/// Whether `dir` names a folder below a drive or the filesystem root.
fn has_folder(dir: &Path) -> bool {
    dir.components()
        .any(|component| matches!(component, Component::Normal(_)))
}

/// Uses the separator the running OS expects, so a descriptor can be written
/// with either.
fn normalise_separators(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.replace('\\', "/")
    }
}

/// The set of directories a descriptor is allowed to read and write.
///
/// Two states, and only two. Either the profile declares no file root and the
/// sandbox is explicitly unrestricted, or it declares roots and every one of
/// them resolved. An empty vector used to mean both "nothing was declared" and
/// "nothing resolved", so one missing environment variable turned the sandbox
/// off instead of stopping the operation, which is the opposite of what a
/// sandbox is for.
#[derive(Debug, Clone)]
pub enum Sandbox {
    /// Allows every path, for the parts of a dry run that only report what a
    /// step would touch, and for a profile that declares no file root at all.
    Unrestricted,
    /// Allows only paths under one of these roots. Never empty.
    Restricted(Vec<PathBuf>),
}

impl Sandbox {
    /// Resolves the declared roots, refusing to build a sandbox at all when one
    /// of them cannot resolve here.
    ///
    /// A root naming a variable this machine does not have used to be dropped,
    /// on the theory that the paths under it would fail on their own. They do
    /// not: dropping the last root leaves an empty list, and an empty list
    /// allowed everything.
    pub fn new(roots: &Roots, resolver: &PathResolver) -> Result<Self, PlatformError> {
        if roots.files.is_empty() {
            return Ok(Self::Unrestricted);
        }
        let mut resolved = Vec::with_capacity(roots.files.len());
        for template in &roots.files {
            let path = resolver.resolve(template).map_err(|error| {
                PlatformError::new(
                    PlatformErrorKind::Io,
                    format!(
                        "Refused to run without a sandbox: the declared folder `{}` does not resolve on this system ({})",
                        template.as_str(),
                        error.message
                    ),
                )
            })?;
            resolved.push(lexically_normalise(&path));
        }
        Ok(Self::Restricted(resolved))
    }

    /// Sandbox allowing everything, for the parts of a dry run that only need
    /// to report what a step would touch.
    pub fn unrestricted() -> Self {
        Self::Unrestricted
    }

    pub fn roots(&self) -> &[PathBuf] {
        match self {
            Self::Unrestricted => &[],
            Self::Restricted(roots) => roots,
        }
    }

    /// Refuses a path that is not inside a declared root.
    ///
    /// The comparison is lexical on the normalised path: `..` segments and
    /// separator noise are folded first, so a template resolved through an
    /// environment variable holding `C:\Users\x\..\y` cannot climb out.
    pub fn ensure_allowed(&self, path: &Path) -> Result<(), PlatformError> {
        let Self::Restricted(roots) = self else {
            return Ok(());
        };
        let candidate = lexically_normalise(path);
        let inside = roots.iter().any(|root| path_starts_with(&candidate, root));
        if inside {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorKind::Io,
                format!(
                    "Refused to touch {}: it is outside this platform's declared folders",
                    path.display()
                ),
            ))
        }
    }
}

/// Folds `.` and `..` without touching the filesystem, because the path may
/// not exist yet (a snapshot restored into a directory the launcher will
/// create) and because `canonicalize` would follow symlinks out of the
/// sandbox.
pub fn lexically_normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Prefix test on whole components, so `C:\Data` never covers `C:\Database`.
/// Case-insensitive on Windows, where it matches how the filesystem compares.
pub(super) fn path_starts_with(candidate: &Path, root: &Path) -> bool {
    let mut candidate_parts = candidate.components();
    for root_part in root.components() {
        let Some(candidate_part) = candidate_parts.next() else {
            return false;
        };
        let equal = if cfg!(windows) {
            candidate_part
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&root_part.as_os_str().to_string_lossy())
        } else {
            candidate_part == root_part
        };
        if !equal {
            return false;
        }
    }
    true
}

/// Whether `path` is `folder` or in it, as they are written or past their
/// links.
pub(super) fn is_inside(path: &Path, folder: &Path) -> bool {
    path_starts_with(&lexically_normalise(path), &lexically_normalise(folder))
        || path_starts_with(&past_links(path), &past_links(folder))
}

/// The real place of `path`, for as much of it as exists.
fn past_links(path: &Path) -> PathBuf {
    let path = lexically_normalise(path);
    path.ancestors()
        .find_map(|there| {
            let real = std::fs::canonicalize(there).ok()?;
            Some(real.join(path.strip_prefix(there).ok()?))
        })
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platforms::descriptor::schema::PathTemplate;

    fn resolver() -> PathResolver {
        let root = if cfg!(windows) {
            "C:\\Users\\demo\\AppData\\Local"
        } else {
            "/home/demo/.local/share"
        };
        PathResolver::from_env([("LOCALAPPDATA", root)])
    }

    fn template(raw: &str) -> PathTemplate {
        PathTemplate::new(raw)
    }

    #[test]
    #[cfg(windows)]
    fn the_documents_folder_is_the_one_windows_names() {
        let documents = dirs::document_dir().expect("a documents folder");
        for name in ["${Documents}/Demo", "${DOCUMENTS}/Demo"] {
            let path = PathResolver::from_process_env().resolve(&template(name));
            assert_eq!(path.unwrap(), documents.join("Demo"));
        }
        // A fabricated machine never answers with the folders of this one.
        assert!(resolver().resolve(&template("${Documents}/Demo")).is_err());
        let moved = PathResolver::from_env([("Documents", "D:\\Papers")]);
        assert_eq!(
            moved.resolve(&template("${Documents}/Demo")).unwrap(),
            PathBuf::from("D:\\Papers\\Demo")
        );
    }

    #[test]
    fn placeholders_expand_and_separators_follow_the_os() {
        let path = resolver()
            .resolve(&template("${LOCALAPPDATA}/Demo/session.json"))
            .unwrap();
        let expected: PathBuf = if cfg!(windows) {
            "C:\\Users\\demo\\AppData\\Local\\Demo\\session.json".into()
        } else {
            "/home/demo/.local/share/Demo/session.json".into()
        };
        assert_eq!(path, expected);
    }

    #[test]
    fn a_missing_variable_is_an_error_not_an_empty_expansion() {
        // An empty expansion would resolve to the filesystem root and the
        // engine would happily walk it.
        let err = resolver()
            .resolve(&template("${NOT_SET_ANYWHERE}/Demo"))
            .unwrap_err();
        assert_eq!(err.kind, PlatformErrorKind::Io);
        assert_eq!(
            err.message,
            "NOT_SET_ANYWHERE is not available on this system"
        );
    }

    #[test]
    fn an_unset_xdg_directory_falls_back_to_its_default_under_home() {
        let resolver = PathResolver::from_env([("HOME", "/home/demo/")]);
        let path = resolver
            .resolve(&template("${XDG_CONFIG_HOME}/Demo"))
            .unwrap();
        assert_eq!(
            path,
            PathBuf::from(normalise_separators("/home/demo/.config/Demo"))
        );

        let exported =
            PathResolver::from_env([("HOME", "/home/demo"), ("XDG_CONFIG_HOME", "/cfg")]);
        let path = exported
            .resolve(&template("${XDG_CONFIG_HOME}/Demo"))
            .unwrap();
        assert_eq!(path, PathBuf::from(normalise_separators("/cfg/Demo")));

        let homeless = PathResolver::from_env(std::iter::empty::<(String, String)>());
        assert!(homeless
            .resolve(&template("${XDG_CONFIG_HOME}/Demo"))
            .is_err());
    }

    #[test]
    fn install_dir_resolves_only_once_the_binary_is_located() {
        let err = resolver()
            .resolve(&template("${installDir}/Config"))
            .unwrap_err();
        assert_eq!(err.message, "The install directory is not known yet");

        let with_dir = resolver().with_install_dir("C:\\Games\\Demo");
        let path = with_dir.resolve(&template("${installDir}/Config")).unwrap();
        assert!(path.ends_with("Config"));
    }

    // Regression: an exported but empty variable expanded to nothing, so
    // `${XDG_CONFIG_HOME}/Demo` became `/Demo` instead of the XDG default.
    #[test]
    fn an_empty_variable_counts_as_unset() {
        let resolver = PathResolver::from_env([("HOME", "/home/demo"), ("XDG_CONFIG_HOME", "")]);
        let path = resolver
            .resolve(&template("${XDG_CONFIG_HOME}/Demo"))
            .unwrap();
        assert_eq!(
            path,
            PathBuf::from(normalise_separators("/home/demo/.config/Demo"))
        );

        let resolver = PathResolver::from_env([("LOCALAPPDATA", " "), ("localappdata", "")]);
        let err = resolver
            .resolve(&template("${LOCALAPPDATA}/Demo"))
            .unwrap_err();
        assert_eq!(err.message, "LOCALAPPDATA is not available on this system");
    }

    #[test]
    fn a_folded_lookup_skips_an_empty_spelling() {
        let resolver =
            PathResolver::from_env([("LocalAppData", ""), ("LOCALAPPDATA", "/data/local")]);
        let path = resolver.resolve(&template("${localappdata}/Demo")).unwrap();
        assert!(path.starts_with(normalise_separators("/data/local")));
    }

    // Regression: a launcher binary at a drive root gave `${installDir}` the
    // whole drive, and the sandbox then accepted any path on it.
    #[test]
    fn an_install_dir_at_a_root_does_not_resolve() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let err = resolver()
            .with_install_dir(root)
            .resolve(&template("${installDir}/Config"))
            .unwrap_err();
        assert_eq!(err.message, "The install directory is not known yet");
    }

    #[test]
    fn trailing_separators_in_a_variable_do_not_double_up() {
        let resolver = PathResolver::from_env([("ROOT", "C:\\Demo\\")]);
        let path = resolver.resolve(&template("${ROOT}/session.json")).unwrap();
        assert_eq!(path.to_string_lossy().matches("\\\\").count(), 0);
    }

    #[test]
    fn sandbox_allows_paths_under_a_declared_root() {
        let roots = Roots {
            files: vec![template("${LOCALAPPDATA}/Demo")],
            registry: Vec::new(),
            credentials: Vec::new(),
        };
        let resolver = resolver();
        let sandbox = Sandbox::new(&roots, &resolver).unwrap();
        let inside = resolver
            .resolve(&template("${LOCALAPPDATA}/Demo/sub/session.json"))
            .unwrap();
        assert!(sandbox.ensure_allowed(&inside).is_ok());
    }

    #[test]
    fn sandbox_refuses_a_sibling_that_merely_shares_a_prefix() {
        let roots = Roots {
            files: vec![template("${LOCALAPPDATA}/Demo")],
            registry: Vec::new(),
            credentials: Vec::new(),
        };
        let resolver = resolver();
        let sandbox = Sandbox::new(&roots, &resolver).unwrap();
        let outside = resolver
            .resolve(&template("${LOCALAPPDATA}/DemoOther/session.json"))
            .unwrap();
        let err = sandbox.ensure_allowed(&outside).unwrap_err();
        assert!(err
            .message
            .contains("outside this platform's declared folders"));
    }

    #[test]
    fn sandbox_refuses_a_path_that_climbs_out_through_a_variable() {
        // The template is clean; the environment is not. Normalising before
        // the prefix test is what catches it.
        let resolver = PathResolver::from_env([("SNEAKY", "C:\\Demo\\..\\Windows\\System32")]);
        let roots = Roots {
            files: vec![template("C:/Demo")],
            registry: Vec::new(),
            credentials: Vec::new(),
        };
        let sandbox = Sandbox::new(&roots, &resolver).unwrap();
        let escaped = resolver.resolve(&template("${SNEAKY}/config.sys")).unwrap();
        assert!(sandbox.ensure_allowed(&escaped).is_err());
    }

    #[test]
    fn a_root_that_cannot_resolve_refuses_the_whole_sandbox() {
        // Dropping it used to leave the other root standing, and dropping the
        // last one left an empty list that allowed every path on the disk.
        let roots = Roots {
            files: vec![
                template("${LOCALAPPDATA}/Demo"),
                template("${MISSING_ON_THIS_EDITION}/Demo"),
            ],
            registry: Vec::new(),
            credentials: Vec::new(),
        };
        let err = Sandbox::new(&roots, &resolver()).unwrap_err();
        assert!(
            err.message.contains("${MISSING_ON_THIS_EDITION}/Demo"),
            "{}",
            err.message
        );
    }

    #[test]
    fn a_profile_declaring_no_file_root_is_unrestricted_on_purpose() {
        let roots = Roots {
            files: Vec::new(),
            registry: Vec::new(),
            credentials: Vec::new(),
        };
        let sandbox = Sandbox::new(&roots, &resolver()).unwrap();
        assert!(matches!(sandbox, Sandbox::Unrestricted));
        assert!(sandbox.ensure_allowed(Path::new("C:/anywhere")).is_ok());
    }

    #[test]
    fn normalisation_keeps_a_leading_parent_segment_it_cannot_fold() {
        assert_eq!(
            lexically_normalise(Path::new("../x")),
            PathBuf::from("../x")
        );
        assert_eq!(
            lexically_normalise(Path::new("a/./b/../c")),
            PathBuf::from("a/c")
        );
    }
}

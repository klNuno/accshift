//! Load-time validation: every rule a descriptor must pass before the engine runs it.

#[allow(unused_imports)]
use super::*;

mod rules;
pub(super) use rules::validate_segments;
use rules::*;
pub use rules::{DOCUMENTS, INSTALL_DIR};

impl Descriptor {
    /// Parse and validate in one step, so no unvalidated descriptor exists.
    /// One that does not ship with accshift may not lead to a prompt for
    /// administrator rights.
    pub fn parse(source: &str, json: &str) -> Result<Self, DescriptorError> {
        let descriptor = Self::parse_shipped(source, json)?;
        for (os, profile) in &descriptor.os {
            let at = format!("os.{}", os.as_str());
            let next = profile.successor.as_deref();
            let next = next.map(|next| (format!("{at}.successor"), next));
            for (at, profile) in [(at, profile)].into_iter().chain(next) {
                if profile.state.write_access.is_some() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{at}.state.writeAccess"),
                        "expected none: only a platform that ships with accshift may ask Windows for write access",
                    ));
                }
            }
        }
        Ok(descriptor)
    }

    /// [`Self::parse`] for the descriptors built into accshift.
    pub(in super::super) fn parse_shipped(
        source: &str,
        json: &str,
    ) -> Result<Self, DescriptorError> {
        let descriptor: Descriptor = serde_json::from_str(json).map_err(|e| {
            DescriptorError::new(
                source,
                format!("line {} column {}", e.line(), e.column()),
                format!("could not be read: {e}"),
            )
        })?;
        descriptor.validate(source)?;
        Ok(descriptor)
    }

    /// The profile for the OS this build runs on, if the platform supports it.
    pub fn current_profile(&self) -> Option<&OsProfile> {
        Os::current().and_then(|os| self.os.get(&os))
    }

    pub fn validate(&self, source: &str) -> Result<(), DescriptorError> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(DescriptorError::new(
                source,
                "schemaVersion",
                format!(
                    "expected {CURRENT_SCHEMA_VERSION}, found {}",
                    self.schema_version
                ),
            ));
        }
        validate_id(source, "id", &self.id)?;
        for (field, value) in [("name", &self.name), ("shortName", &self.short_name)] {
            if value.trim().is_empty() {
                return Err(DescriptorError::new(
                    source,
                    field,
                    "expected a non-empty display name, found an empty string",
                ));
            }
        }
        if self.os.is_empty() {
            return Err(DescriptorError::new(
                source,
                "os",
                "expected at least one of `windows`, `macos` or `linux`, found none",
            ));
        }
        for (os, profile) in &self.os {
            profile.validate(source, &format!("os.{}", os.as_str()), &self.id, *os)?;
        }
        Ok(())
    }
}

pub(super) fn validate_id(source: &str, field: &str, id: &str) -> Result<(), DescriptorError> {
    let ok = !id.is_empty()
        && id.len() <= 32
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(DescriptorError::new(
            source,
            field,
            format!("expected 1 to 32 lowercase letters, digits or `-`, found `{id}`"),
        ))
    }
}

impl OsProfile {
    pub(super) fn validate(
        &self,
        source: &str,
        field: &str,
        platform_id: &str,
        os: Os,
    ) -> Result<(), DescriptorError> {
        // The escape hatch is per platform, and it is checked here rather than
        // where the source is validated so the allowlist reads once.
        let mut hooks = Vec::new();
        if let IdentitySource::NativeHook { name, .. } = &self.identity.source {
            hooks.push((format!("{field}.identity.source.name"), name));
        }
        for (index, named) in self.identity.name.iter().enumerate() {
            if let NameSource::NativeHook { name, .. } = named {
                hooks.push((format!("{field}.identity.name[{index}].name"), name));
            }
        }
        for (at, name) in hooks {
            if !NATIVE_HOOK_ALLOWLIST.contains(&platform_id) {
                return Err(DescriptorError::new(
                    source,
                    at,
                    format!(
                        "expected no native hook: only {} may name one, found `{name}` on `{platform_id}`",
                        NATIVE_HOOK_ALLOWLIST.join(", ")
                    ),
                ));
            }
        }

        for (index, root) in self.roots.files.iter().enumerate() {
            let at = format!("{field}.roots.files[{index}]");
            root.validate(source, &at)?;
            validate_root_placeholders(source, &at, root, os)?;
            validate_root_depth(source, &at, root)?;
        }
        for (index, root) in self.roots.registry.iter().enumerate() {
            validate_registry_key(
                source,
                &format!("{field}.roots.registry[{index}].key"),
                &root.key,
            )?;
        }

        for (index, target) in self.roots.credentials.iter().enumerate() {
            let at = format!("{field}.roots.credentials[{index}]");
            if os != Os::Windows {
                return Err(DescriptorError::new(
                    source,
                    at,
                    "expected none: only Windows has a Credential Manager",
                ));
            }
            if target.is_empty() || target != target.trim() {
                return Err(DescriptorError::new(
                    source,
                    at,
                    format!("expected the full name of a credential, found `{target}`"),
                ));
            }
        }

        if !self.detect.executable_resolves && self.detect.path_exists.is_empty() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.detect"),
                "expected `executableResolves` or at least one `pathExists` entry, found neither",
            ));
        }
        for (index, path) in self.detect.path_exists.iter().enumerate() {
            path.validate(source, &format!("{field}.detect.pathExists[{index}]"))?;
        }

        if let Some(session) = &self.session {
            session.validate(source, &format!("{field}.session"), &self.state)?;
        }

        match &self.executable {
            Some(executable) => executable.validate(source, &format!("{field}.executable"), os)?,
            None => {
                if self.detect.executable_resolves {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.executable"),
                        "expected an executable block, found none while `detect.executableResolves` is set",
                    ));
                }
                if self.launch.is_some() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.executable"),
                        "expected an executable block, found none while `launch` is set",
                    ));
                }
            }
        }

        self.identity
            .validate(source, &format!("{field}.identity"), &self.roots)?;
        for (index, named) in self.identity.name.iter().enumerate() {
            let at = format!("{field}.identity.name[{index}]");
            named.validate(source, &at, &self.state, &self.roots)?;
        }
        self.validate_state(source, field, os)?;

        if let Some(launch) = &self.launch {
            let guard = launch.args_only_for.trim();
            if !guard.is_empty() && guard.contains(['/', '\\']) {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.launch.argsOnlyFor"),
                    format!("expected a bare binary name, found `{guard}`"),
                ));
            }
            let packaged = self
                .executable
                .as_ref()
                .is_some_and(|executable| executable.packages().next().is_some());
            if packaged && !launch.args.is_empty() {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.launch.args"),
                    "expected none: Windows starts a packaged app without arguments",
                ));
            }
            if !guard.is_empty() && launch.args.is_empty() {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.launch.args"),
                    "expected the arguments `argsOnlyFor` guards, found none",
                ));
            }
        }

        for (index, process) in self.close.processes.iter().enumerate() {
            if process.trim().is_empty() || process.contains(['/', '\\']) {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.close.processes[{index}]"),
                    format!("expected a bare process name, found `{process}`"),
                ));
            }
        }

        for (index, name) in self.close.inside_install_dir.iter().enumerate() {
            let mut processes = self.close.processes.iter();
            if !processes.any(|process| process.eq_ignore_ascii_case(name)) {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.close.insideInstallDir[{index}]"),
                    format!("expected one of the names in `close.processes`, found `{name}`"),
                ));
            }
        }
        if os == Os::Linux && !self.close.inside_install_dir.is_empty() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.close.insideInstallDir"),
                "expected none: on Linux a launcher may run from another folder than its binary",
            ));
        }
        if !self.close.inside_install_dir.is_empty() && self.executable.is_none() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.executable"),
                "expected an executable block, found none while `close.insideInstallDir` is set",
            ));
        }

        for (index, condition) in self
            .setup
            .trigger
            .iter()
            .chain(self.setup.confirm.iter())
            .enumerate()
        {
            condition.validate(source, &format!("{field}.setup[{index}]"), &self.roots)?;
        }

        if !self.state.is_empty() && self.close.processes.is_empty() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.close.processes"),
                "expected the processes to close before session files are replaced, found none",
            ));
        }

        if let Some(next) = &self.successor {
            let at = format!("{field}.successor");
            self.validate_successor(source, &at, next)?;
            next.validate(source, &at, platform_id, os)?;
        }

        Ok(())
    }

    /// Both generations share the accounts and their snapshot directories.
    fn validate_successor(
        &self,
        source: &str,
        field: &str,
        next: &OsProfile,
    ) -> Result<(), DescriptorError> {
        if next.successor.is_some() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.successor"),
                "expected none: a successor has no successor of its own",
            ));
        }
        if next.executable.is_none() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.executable"),
                "expected an executable block: finding it is what puts the successor in charge",
            ));
        }
        if next.identity.format != self.identity.format {
            return Err(DescriptorError::new(
                source,
                format!("{field}.identity.format"),
                "expected the format of the profile it replaces: the accounts are the same",
            ));
        }
        let shared = next.state.snapshot_names().find(|name| {
            self.state
                .snapshot_names()
                .any(|other| other.eq_ignore_ascii_case(name))
        });
        if let Some(name) = shared {
            return Err(DescriptorError::new(
                source,
                format!("{field}.state"),
                format!(
                    "expected `snapshot` names the profile it replaces does not use, found `{name}`"
                ),
            ));
        }
        Ok(())
    }

    /// The folder is one of the launcher, asked for once it is closed.
    fn validate_write_access(
        &self,
        source: &str,
        field: &str,
        folder: &PathTemplate,
        os: Os,
    ) -> Result<(), DescriptorError> {
        let at = format!("{field}.state.writeAccess");
        if os != Os::Windows {
            return Err(DescriptorError::new(
                source,
                at,
                "expected none: only Windows can be asked for write access",
            ));
        }
        folder.validate(source, &at)?;
        validate_in_file_roots(source, &at, folder, &self.roots)?;
        let below = folder
            .as_str()
            .strip_prefix(&format!("${{{INSTALL_DIR}}}/"))
            .filter(|below| !below.is_empty() && !below.contains("${"));
        if below.is_none() {
            return Err(DescriptorError::new(
                source,
                at,
                format!(
                    "expected a folder below `${{{INSTALL_DIR}}}/`, found `{}`",
                    folder.as_str()
                ),
            ));
        }
        if !self.close.before_capture {
            return Err(DescriptorError::new(
                source,
                format!("{field}.close.beforeCapture"),
                "expected `true`: write access is asked for once the launcher is closed, before anything changes",
            ));
        }
        Ok(())
    }

    pub(super) fn validate_state(
        &self,
        source: &str,
        field: &str,
        os: Os,
    ) -> Result<(), DescriptorError> {
        // Left behind by a switch, the file would still name the account that
        // left, and the next capture would go under it.
        let id_source = &self.identity.source;
        if id_source.session_file().is_some()
            && self.state.identity_items(id_source).next().is_none()
        {
            return Err(DescriptorError::new(
                source,
                format!("{field}.identity.source.path"),
                "expected the `live` location of a `state.files` item, or of the `state.jsonMembers` item that has the key: the id must follow the session",
            ));
        }

        for (index, item) in self.state.files.iter().enumerate() {
            let at = format!("{field}.state.files[{index}]");
            validate_spec_in_file_roots(
                source,
                &format!("{at}.live"),
                &item.live,
                &self.roots,
                false,
            )?;
            validate_snapshot_name(source, &format!("{at}.snapshot"), &item.snapshot)?;
        }
        for (index, item) in self.state.json_members.iter().enumerate() {
            let at = format!("{field}.state.jsonMembers[{index}]");
            validate_spec_in_file_roots(
                source,
                &format!("{at}.live"),
                &item.live,
                &self.roots,
                false,
            )?;
            validate_snapshot_name(source, &format!("{at}.snapshot"), &item.snapshot)?;
            let start = |name: &'_ String| name.strip_suffix('*').unwrap_or(name).to_string();
            if item.members.is_empty() || item.members.iter().any(|name| start(name).is_empty()) {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.members"),
                    "expected the names of the members to keep, found none or an empty one",
                ));
            }
            if self
                .state
                .files
                .iter()
                .any(|file| may_be_one_file(&file.live, &item.live))
            {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.live"),
                    "expected a file no `state.files` item takes whole",
                ));
            }
            let taken = |folder: &PathTemplate| {
                let mut places = item.live.candidates().iter();
                places.any(|place| may_hold(folder, place))
            };
            let mut folders = self.state.directories.iter().map(|dir| &dir.live);
            if folders.any(|dir| dir.candidates().iter().any(taken))
                || self.state.caches.iter().any(taken)
            {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.live"),
                    "expected a file outside the folders of `state.directories` and `state.caches`: they are replaced or emptied whole",
                ));
            }
            // Two items may share a file, to give their members other flags.
            // The second one looks for what the first one prepared.
            let earlier = &self.state.json_members[..index];
            if let Some(other) = earlier.iter().position(|other| {
                other.live != item.live && may_be_one_file(&other.live, &item.live)
            }) {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.live"),
                    format!("expected the exact text of the `live` of `state.jsonMembers[{other}]`, which may be the same file"),
                ));
            }
            let earlier = earlier
                .iter()
                .filter(|other| other.live == item.live)
                .flat_map(|other| &other.members);
            for (position, name) in item.members.iter().enumerate() {
                let shared = |other: &String| {
                    names_member(other, &start(name)) || names_member(name, &start(other))
                };
                if item.members[..position].iter().any(shared) || earlier.clone().any(shared) {
                    return Err(DescriptorError::new(
                        source,
                        format!("{at}.members[{position}]"),
                        format!("expected each member of a file once, found `{name}` twice"),
                    ));
                }
            }
        }
        for (index, item) in self.state.directories.iter().enumerate() {
            let at = format!("{field}.state.directories[{index}]");
            validate_spec_in_file_roots(
                source,
                &format!("{at}.live"),
                &item.live,
                &self.roots,
                false,
            )?;
            validate_snapshot_name(source, &format!("{at}.snapshot"), &item.snapshot)?;
        }
        for (index, path) in self.state.caches.iter().enumerate() {
            let at = format!("{field}.state.caches[{index}]");
            path.validate(source, &at)?;
            validate_inside_file_roots(source, &at, path, &self.roots)?;
        }
        for (index, condition) in self.state.capture_when.iter().enumerate() {
            condition.validate(
                source,
                &format!("{field}.state.captureWhen[{index}]"),
                &self.roots,
            )?;
        }
        if let Some(folder) = &self.state.write_access {
            self.validate_write_access(source, field, folder, os)?;
        }
        for (index, item) in self.state.registry_values.iter().enumerate() {
            let at = format!("{field}.state.registryValues[{index}]");
            validate_registry_key(source, &format!("{at}.key"), &item.key)?;
            validate_in_registry_roots(
                source,
                &format!("{at}.key"),
                item.root,
                &item.key,
                &self.roots,
            )?;
            if item.value.trim().is_empty() {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.value"),
                    "expected a registry value name, found an empty string",
                ));
            }
            validate_snapshot_name(source, &format!("{at}.snapshot"), &item.snapshot)?;
        }

        for (index, item) in self.state.credentials.iter().enumerate() {
            let at = format!("{field}.state.credentials[{index}]");
            validate_in_credential_roots(
                source,
                &format!("{at}.target"),
                &item.target,
                &self.roots,
            )?;
            validate_snapshot_name(source, &format!("{at}.snapshot"), &item.snapshot)?;
        }

        // Two entries writing the same snapshot name would silently overwrite
        // each other, and the loser would restore the winner's bytes.
        let snapshot_names: Vec<&str> = self.state.snapshot_names().collect();
        for (index, name) in snapshot_names.iter().enumerate() {
            if snapshot_names[..index]
                .iter()
                .any(|earlier| earlier.eq_ignore_ascii_case(name))
            {
                return Err(DescriptorError::new(
                    source,
                    format!("{field}.state"),
                    format!("expected every `snapshot` name to be unique, found `{name}` twice"),
                ));
            }
        }

        Ok(())
    }
}

impl Executable {
    pub(super) fn validate(
        &self,
        source: &str,
        field: &str,
        os: Os,
    ) -> Result<(), DescriptorError> {
        if self.file_name.trim().is_empty() || self.file_name.contains(['/', '\\']) {
            return Err(DescriptorError::new(
                source,
                format!("{field}.fileName"),
                format!("expected a bare binary name, found `{}`", self.file_name),
            ));
        }
        validate_segments(source, &format!("{field}.fileName"), &self.file_name)?;
        if self.candidates.is_empty() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.candidates"),
                "expected at least one place to look for the binary, found none",
            ));
        }
        for (index, probe) in self.relative_probes.iter().enumerate() {
            let at = format!("{field}.relativeProbes[{index}]");
            validate_relative(source, &at, probe, "a relative sub-directory")?;
        }
        for (index, candidate) in self.candidates.iter().enumerate() {
            let at = format!("{field}.candidates[{index}]");
            match candidate {
                ExecutableCandidate::Path { template } => {
                    template.validate(source, &format!("{at}.template"))?;
                    if template.placeholders().iter().any(|p| p == INSTALL_DIR) {
                        return Err(DescriptorError::new(
                            source,
                            format!("{at}.template"),
                            "expected a template that does not use `${installDir}`: the install directory is what this candidate resolves",
                        ));
                    }
                    // Same anchors as a root: a candidate built on `${ComSpec}`
                    // or a literal system path would let a shared descriptor
                    // launch any program on every switch.
                    validate_root_placeholders(source, &format!("{at}.template"), template, os)?;
                    if !template.as_str().trim_start().starts_with("${") {
                        return Err(DescriptorError::new(
                            source,
                            format!("{at}.template"),
                            format!(
                                "expected a template starting with one of {}, found `{}`",
                                known_root_placeholders(os)
                                    .iter()
                                    .filter(|name| **name != INSTALL_DIR)
                                    .map(|name| format!("${{{name}}}"))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                template.as_str()
                            ),
                        ));
                    }
                }
                ExecutableCandidate::Registry { key, value, .. } => {
                    validate_registry_key(source, &format!("{at}.key"), key)?;
                    if value.trim().is_empty() {
                        return Err(DescriptorError::new(
                            source,
                            format!("{at}.value"),
                            "expected a registry value name, found an empty string",
                        ));
                    }
                }
                ExecutableCandidate::Package(package) => {
                    package.validate(source, &at, os, &self.file_name)?
                }
                ExecutableCandidate::UninstallEntry {
                    display_name,
                    value,
                } => {
                    if display_name.trim().is_empty() {
                        return Err(DescriptorError::new(
                            source,
                            format!("{at}.displayName"),
                            "expected the name the launcher registers under, found an empty string",
                        ));
                    }
                    if value.trim().is_empty() {
                        return Err(DescriptorError::new(
                            source,
                            format!("{at}.value"),
                            "expected a registry value name, found an empty string",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl PackageCandidate {
    fn validate(
        &self,
        source: &str,
        field: &str,
        os: Os,
        file_name: &str,
    ) -> Result<(), DescriptorError> {
        if os != Os::Windows {
            return Err(DescriptorError::new(
                source,
                format!("{field}.kind"),
                "expected another kind: only Windows has packages",
            ));
        }
        // Both end up in what Windows is asked to open: nothing but names.
        let plain = |text: &str, extra: &str| {
            !text.is_empty()
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        let family = self
            .family
            .split_once('_')
            .is_some_and(|(name, publisher)| {
                plain(name, ".-") && publisher.len() == 13 && plain(publisher, "")
            });
        if !family {
            return Err(DescriptorError::new(
                source,
                format!("{field}.family"),
                format!(
                    "expected a package family name, `<name>_<publisher id>`, found `{}`",
                    self.family
                ),
            ));
        }
        if !plain(&self.application_id, ".") {
            return Err(DescriptorError::new(
                source,
                format!("{field}.applicationId"),
                format!(
                    "expected the id of an application of the package, found `{}`",
                    self.application_id
                ),
            ));
        }
        let at = format!("{field}.binary");
        validate_relative(source, &at, &self.binary, "a path inside the package")?;
        let last = self.binary.rsplit(['/', '\\']).next().unwrap_or_default();
        if !last.eq_ignore_ascii_case(file_name) {
            return Err(DescriptorError::new(
                source,
                at,
                format!(
                    "expected a path ending with `fileName` ({file_name}), found `{}`",
                    self.binary
                ),
            ));
        }
        Ok(())
    }
}

impl NameSource {
    /// A name read out of the session has to be read out of its copies too, or
    /// only the account signed in right now would have one.
    fn validate(
        &self,
        source: &str,
        field: &str,
        state: &State,
        roots: &Roots,
    ) -> Result<(), DescriptorError> {
        match self {
            NameSource::JsonFile { path, key, claim } => {
                if !state.files.iter().any(|item| item.live == *path) {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.path"),
                        "expected the `live` path of a file in `state.files`, written the same way",
                    ));
                }
                validate_json_key(source, &format!("{field}.key"), key)?;
                if claim.trim() != claim {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.claim"),
                        format!("expected the name of a claim, found `{claim}`"),
                    ));
                }
                Ok(())
            }
            NameSource::Credential { target, key } => {
                if !state.credentials.iter().any(|item| item.target == *target) {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.target"),
                        format!("expected a `target` of `state.credentials`, found `{target}`"),
                    ));
                }
                validate_json_key(source, &format!("{field}.key"), key)
            }
            NameSource::NativeHook { name, paths } => {
                let hook = hooks::name_hook(name).ok_or_else(|| {
                    DescriptorError::new(
                        source,
                        format!("{field}.name"),
                        format!(
                            "expected one of {}, found `{name}`",
                            hooks::name_hook_names().join(", ")
                        ),
                    )
                })?;
                validate_hook_paths(source, field, name, hook.required_paths(), paths, roots)
            }
        }
    }
}

impl Identity {
    pub(super) fn validate(
        &self,
        source: &str,
        field: &str,
        roots: &Roots,
    ) -> Result<(), DescriptorError> {
        if self.format.max_length == 0 || self.format.max_length > 256 {
            return Err(DescriptorError::new(
                source,
                format!("{field}.format.maxLength"),
                format!("expected 1 to 256, found {}", self.format.max_length),
            ));
        }
        if self.format.min_length == 0 || self.format.min_length > self.format.max_length {
            return Err(DescriptorError::new(
                source,
                format!("{field}.format.minLength"),
                format!(
                    "expected 1 to maxLength ({}), found {}",
                    self.format.max_length, self.format.min_length
                ),
            ));
        }
        for (index, discovery) in self.discovery.iter().enumerate() {
            let at = format!("{field}.discovery[{index}]");
            match discovery {
                Discovery::DirectoryEntries {
                    path,
                    strip_prefixes,
                    ..
                } => {
                    path.validate(source, &format!("{at}.path"))?;
                    validate_in_file_roots(source, &format!("{at}.path"), path, roots)?;
                    for (prefix_index, prefix) in strip_prefixes.iter().enumerate() {
                        if prefix.is_empty() {
                            return Err(DescriptorError::new(
                                source,
                                format!("{at}.stripPrefixes[{prefix_index}]"),
                                "expected a prefix to strip, found an empty string",
                            ));
                        }
                    }
                }
            }
        }
        if self.blocklist_on_forget && self.discovery.is_empty() {
            return Err(DescriptorError::new(
                source,
                format!("{field}.blocklistOnForget"),
                "expected at least one `discovery` entry: nothing can resurrect a forgotten account without one",
            ));
        }
        match &self.source {
            IdentitySource::Registry { root, key, value } => {
                validate_registry_key(source, &format!("{field}.source.key"), key)?;
                validate_in_registry_roots(
                    source,
                    &format!("{field}.source.key"),
                    *root,
                    key,
                    roots,
                )?;
                if value.trim().is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.source.value"),
                        "expected a registry value name, found an empty string",
                    ));
                }
            }
            IdentitySource::Synthetic => {
                if self.current == CurrentSource::Identity {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.current"),
                        "expected `config`: a synthetic id has no live source to read the current account from, found `identity`",
                    ));
                }
            }
            IdentitySource::LogTail {
                path,
                tail_bytes,
                line_contains,
                prefix,
                near_word,
            } => {
                path.validate(source, &format!("{field}.source.path"))?;
                validate_in_file_roots(source, &format!("{field}.source.path"), path, roots)?;
                if *tail_bytes == 0 {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.source.tailBytes"),
                        "expected a tail size above zero, found 0",
                    ));
                }
                if line_contains.trim().is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.source.lineContains"),
                        "expected the marker that identifies a sign-in line, found an empty string",
                    ));
                }
                if prefix.is_empty() && near_word.is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.source.prefix"),
                        "expected `prefix` or `nearWord`, found neither: without one, any id on the line would do",
                    ));
                }
            }
            IdentitySource::JsonFile { path, key } => {
                validate_spec_in_file_roots(
                    source,
                    &format!("{field}.source.path"),
                    path,
                    roots,
                    false,
                )?;
                validate_json_key(source, &format!("{field}.source.key"), key)?;
            }
            IdentitySource::IniFile { path, key, .. } => {
                validate_spec_in_file_roots(
                    source,
                    &format!("{field}.source.path"),
                    path,
                    roots,
                    false,
                )?;
                if key.trim().is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.source.key"),
                        "expected a key name, found an empty string",
                    ));
                }
            }
            IdentitySource::NativeHook { name, paths } => {
                let hook = validate_hook_name(source, &format!("{field}.source.name"), name)?;
                let at = format!("{field}.source");
                validate_hook_paths(source, &at, name, hook.required_paths(), paths, roots)?;
            }
        }
        Ok(())
    }
}

impl Condition {
    pub(super) fn validate(
        &self,
        source: &str,
        field: &str,
        roots: &Roots,
    ) -> Result<(), DescriptorError> {
        match self {
            Condition::NewIdentity | Condition::IdentityPresent => Ok(()),
            Condition::AnyOf { conditions } => {
                if conditions.is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.conditions"),
                        "expected at least one nested condition, found an empty list",
                    ));
                }
                for (index, nested) in conditions.iter().enumerate() {
                    nested.validate(source, &format!("{field}.conditions[{index}]"), roots)?;
                }
                Ok(())
            }
            Condition::PathNonEmpty {
                path, min_bytes, ..
            } => {
                validate_spec_in_file_roots(source, &format!("{field}.path"), path, roots, true)?;
                if *min_bytes == Some(0) {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.minBytes"),
                        "expected a size above zero, found 0: an empty file is no content",
                    ));
                }
                Ok(())
            }
            Condition::PathFresh { path, window_ms } => {
                validate_spec_in_file_roots(source, &format!("{field}.path"), path, roots, true)?;
                if *window_ms == 0 {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.windowMs"),
                        "expected a freshness window above zero, found 0",
                    ));
                }
                Ok(())
            }
            Condition::JsonValue { path, key } => {
                validate_spec_in_file_roots(source, &format!("{field}.path"), path, roots, false)?;
                let names = key.strip_suffix('*').unwrap_or(key);
                validate_json_key(source, &format!("{field}.key"), names)
            }
            Condition::CredentialPresent { target } => {
                validate_in_credential_roots(source, &format!("{field}.target"), target, roots)
            }
            Condition::SinceStart { ms } => {
                if *ms == 0 {
                    return Err(DescriptorError::new(
                        source,
                        format!("{field}.ms"),
                        "expected a delay above zero, found 0: a condition that always holds is not one",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// At most this many offline reads per descriptor.
const MAX_SESSION_CHECKS: usize = 8;

impl SessionRules {
    pub(super) fn validate(
        &self,
        source: &str,
        field: &str,
        state: &State,
    ) -> Result<(), DescriptorError> {
        if self.not_remembered.len() > MAX_SESSION_CHECKS {
            return Err(DescriptorError::new(
                source,
                format!("{field}.notRemembered"),
                format!(
                    "expected at most {MAX_SESSION_CHECKS} checks, found {}",
                    self.not_remembered.len()
                ),
            ));
        }
        for (index, check) in self.not_remembered.iter().enumerate() {
            let at = format!("{field}.notRemembered[{index}]");
            if !state
                .files
                .iter()
                .any(|file| file.snapshot == check.snapshot)
            {
                return Err(DescriptorError::new(
                    source,
                    format!("{at}.snapshot"),
                    format!(
                        "expected the snapshot name of a `state.files` item, found `{}`",
                        check.snapshot
                    ),
                ));
            }
            for (name, value) in [("section", &check.section), ("key", &check.key)] {
                if value.trim().is_empty() {
                    return Err(DescriptorError::new(
                        source,
                        format!("{at}.{name}"),
                        "expected a non-empty name, found an empty string",
                    ));
                }
            }
        }
        Ok(())
    }
}

//! A read-only inventory of account references after an import. Neither
//! display names nor the presence of a launcher prove that a session works.

use std::collections::{BTreeMap, BTreeSet};

use accshift_app::backend::Backend;
use accshift_app::folders::{ItemKind, ROOT_KEY_PREFIX};
use accshift_app::i18n::{translate, Locale};
use accshift_app::platforms::{riot, PlatformRegistry, RuntimeOs};
use accshift_app::stores::ClientStores;

type Accounts = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Default)]
pub(super) struct References {
    platforms: BTreeMap<String, Accounts>,
    missing_personas: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRow {
    pub title: String,
    pub detail: String,
    pub open: Option<String>,
    pub configure: bool,
}

impl References {
    pub(super) fn collect(stores: &ClientStores, locale: Locale) -> Self {
        let mut refs = Self::default();
        let folders = stores.folders();
        for (key, items) in &folders.item_order {
            let folder = folders.folder(key);
            let platform = key
                .strip_prefix(ROOT_KEY_PREFIX)
                .or_else(|| folder.map(|f| f.platform.as_str()));
            if let Some(id) = platform {
                for item in items.iter().filter(|item| item.kind == ItemKind::Account) {
                    let labels = refs
                        .platforms
                        .entry(id.to_owned())
                        .or_default()
                        .entry(item.id.clone())
                        .or_default();
                    if let Some(folder) = folder {
                        labels.insert(format!(
                            "{} · {}",
                            translate(locale, "settings.restoreFolder"),
                            folder.name
                        ));
                    }
                }
            }
        }
        let shortcuts = &stores.settings().global_shortcuts;
        for binding in &shortcuts.accounts {
            refs.platforms
                .entry(binding.platform_id.clone())
                .or_default()
                .entry(binding.account_id.clone())
                .or_default()
                .insert(binding.keys.clone());
        }
        for persona in stores.personas() {
            for target in &persona.assignments {
                let labels = refs
                    .platforms
                    .entry(target.platform_id.clone())
                    .or_default()
                    .entry(target.account_id.clone())
                    .or_default();
                labels.insert(format!(
                    "{} · {}",
                    translate(locale, "personas.title"),
                    persona.name
                ));
                for binding in shortcuts
                    .personas
                    .iter()
                    .filter(|s| s.persona_id == persona.id)
                {
                    labels.insert(binding.keys.clone());
                }
            }
        }
        for binding in &shortcuts.personas {
            if !stores.personas().iter().any(|p| p.id == binding.persona_id) {
                refs.missing_personas.push(binding.keys.clone());
            }
        }
        refs
    }

    pub(super) fn check(
        &self,
        backend: &dyn Backend,
        registry: &PlatformRegistry,
        enabled: &[String],
        os: RuntimeOs,
        locale: Locale,
    ) -> Vec<CheckRow> {
        let t = |key| translate(locale, key);
        let mut rows = Vec::new();
        if !self.missing_personas.is_empty() {
            rows.push(CheckRow {
                title: t("settings.restoreOrphan"),
                detail: self.missing_personas.join(", "),
                open: None,
                configure: false,
            });
        }
        if self.platforms.is_empty() {
            return rows;
        }
        let installed = backend.platform_detect_installed().ok();
        for (id, accounts) in &self.platforms {
            let def = registry.definition(id);
            let title = def.map_or(id.as_str(), |d| d.name.as_str()).to_string();
            let supported = def.is_some_and(|d| d.supports(os));
            let open = (supported && enabled.contains(id)).then(|| id.clone());
            let missing_client = installed.as_ref().is_some_and(|list| !list.contains(id));
            let configure = open.is_none() || missing_client;
            let mut found = BTreeSet::new();
            let mut detail = if !supported {
                t("settings.restoreAbsent")
            } else if open.is_none() {
                t("settings.restoreDisabled")
            } else if missing_client {
                t("settings.restoreAbsent")
            } else if let Some(local) = inventory(backend, registry, id, os) {
                found.extend(accounts.keys().filter(|key| local.get(*key) == Some(&None)));
                let mut summary = format!(
                    "{} · {}/{}",
                    t("settings.restoreFound"),
                    found.len(),
                    accounts.len()
                );
                if found.len() < accounts.len() {
                    summary.push_str(&format!(
                        "\n{} · {}",
                        t("settings.restoreReconnect"),
                        accounts.len() - found.len()
                    ));
                }
                for name in accounts.keys().filter_map(|key| local.get(key)?.as_ref()) {
                    summary.push_str(&format!("\n{name}"));
                }
                summary
            } else {
                t("settings.restoreUnknown")
            };
            let missing: BTreeSet<_> = accounts
                .iter()
                .filter(|(key, _)| !found.contains(key))
                .flat_map(|(_, labels)| labels)
                .collect();
            for label in missing {
                detail.push('\n');
                detail.push_str(label);
            }
            rows.push(CheckRow {
                title,
                detail,
                open,
                configure,
            });
        }
        rows
    }
}

/// A present key is a local account. Only accounts known to need another
/// login carry a label. Never use that label to resolve a restored link.
fn inventory(
    backend: &dyn Backend,
    registry: &PlatformRegistry,
    id: &str,
    os: RuntimeOs,
) -> Option<BTreeMap<String, Option<String>>> {
    let raw = backend.platform_get_accounts(id).ok()?;
    raw.as_array()?;
    let mut reconnect: BTreeSet<_> = backend
        .session_marks(id)
        .ok()?
        .into_iter()
        .filter(|m| matches!(m.state.as_str(), "expired" | "passwordNeeded"))
        .map(|m| m.account_id)
        .collect();
    let accounts = if id == "riot" {
        if os == RuntimeOs::Windows {
            reconnect.extend(backend.riot_check_sessions().ok()?);
        }
        // Do not replace the live adapter's profile cache from a backup job.
        let profiles = riot::RiotProfile::list(&raw);
        reconnect.extend(
            profiles
                .iter()
                .filter(|p| p.snapshot_state != "ready")
                .map(|p| p.id.clone()),
        );
        profiles.iter().map(riot::to_riot_account).collect()
    } else {
        registry.adapter(id)?.to_accounts(&raw)
    };
    Some(
        accounts
            .into_iter()
            .map(|account| {
                let label = reconnect
                    .contains(&account.id)
                    .then_some(account.display_name);
                (account.id, label)
            })
            .collect(),
    )
}

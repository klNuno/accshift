//! The command palette: fuzzy matching, the command registry, and the
//! filtering, grouping and selection of the palette list.

use crate::display::{account_fields, fold_search_text, AccountField};
use crate::folders::FolderInfo;
use crate::i18n::{translate, Locale};
use crate::personas::Persona;
use crate::platforms::{PlatformAccount, PlatformDef};
use crate::stores::{StringMapStore, ViewMode};
use crate::text::Text;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

// ------------------------------------------------------------- fuzzy

/// NFD, combining diacritics dropped, lowercased. The same fold as the grid
/// search.
pub fn fold_text(text: &str) -> String {
    fold_search_text(text)
}

/// The fuzzy score of `query` in `target`, over UTF-16 units.
fn score_folded(query: &[u16], target: &[u16]) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let mut score: i64 = 0;
    let mut ti = 0usize;
    let mut last_match: i64 = -2;
    for &ch in query {
        let found = target
            .get(ti..)
            .and_then(|rest| rest.iter().position(|&unit| unit == ch))
            .map(|offset| ti + offset)?;
        if found as i64 == last_match + 1 {
            score += 6;
        }
        if found == 0
            || target[found - 1] == u16::from(b' ')
            || target[found - 1] == u16::from(b'-')
        {
            score += 8;
        }
        score += 1;
        // A small penalty for skipped distance keeps tight matches on top.
        score -= ((found - ti) as i64).min(4);
        last_match = found as i64;
        ti = found + 1;
    }
    // Shorter targets win ties.
    score += (12 - (target.len() / 4) as i64).max(0);
    Some(score)
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// The folded targets, memoised (cleared at 4096 entries).
#[derive(Debug, Clone, Default)]
pub struct FoldCache {
    entries: HashMap<String, Vec<u16>>,
}

impl FoldCache {
    pub const MAX: usize = 4096;

    fn get(&mut self, text: &str) -> Vec<u16> {
        if let Some(hit) = self.entries.get(text) {
            return hit.clone();
        }
        if self.entries.len() >= Self::MAX {
            self.entries.clear();
        }
        let folded = utf16(&fold_text(text));
        self.entries.insert(text.to_string(), folded.clone());
        folded
    }
}

/// The best score over a title and its keywords; a keyword hit counts 2 less
/// than the same title hit.
pub fn fuzzy_score_all(
    cache: &mut FoldCache,
    query: &str,
    title: &str,
    keywords: &[String],
) -> Option<i64> {
    best_match(cache, &utf16(&fold_text(query)), title, keywords).map(|(_, score)| score)
}

fn best_match(
    cache: &mut FoldCache,
    query: &[u16],
    title: &str,
    keywords: &[String],
) -> Option<(bool, i64)> {
    let target = cache.get(title);
    let mut best = score_folded(query, &target).map(|score| (query == target, score));
    for keyword in keywords {
        let target = cache.get(keyword);
        if let Some(score) = score_folded(query, &target) {
            best = best.max(Some((query == target, score - 2)));
        }
    }
    best
}

// ---------------------------------------------------------- registry

/// The group a command is listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteSection {
    Accounts,
    Personas,
    Actions,
    Navigation,
}

impl PaletteSection {
    /// `SECTION_ORDER`.
    pub const ORDER: [PaletteSection; 4] = [
        PaletteSection::Accounts,
        PaletteSection::Personas,
        PaletteSection::Actions,
        PaletteSection::Navigation,
    ];

    /// `SECTION_LABEL_KEYS`.
    pub fn label_key(self) -> &'static str {
        match self {
            PaletteSection::Accounts => "palette.sectionAccounts",
            PaletteSection::Personas => "titlebar.personas",
            PaletteSection::Actions => "palette.sectionActions",
            PaletteSection::Navigation => "palette.sectionNavigation",
        }
    }
}

/// What running a command does.
#[derive(Debug, Clone, PartialEq)]
pub enum PaletteAction {
    /// Cancel a conflicting add flow, then switch.
    SwitchToAccount {
        platform_id: String,
        account_id: String,
    },
    SwitchPersona(String),
    AddAccount,
    RefreshAccounts,
    NewFolder,
    ToggleViewMode,
    ZoomReset,
    ToggleBulkEdit,
    OpenPersonas,
    ApplyUpdate,
    /// Close personas, change tab.
    ChangeTab(String),
    SearchPlatform(String),
    OpenFolder {
        platform_id: String,
        folder_id: String,
    },
    NavigateToParent,
    /// Close personas, toggle settings.
    ToggleSettings,
}

/// One palette entry.
#[derive(Debug, Clone, PartialEq)]
pub struct PaletteCommand {
    pub id: String,
    pub section: PaletteSection,
    pub title: Text,
    /// Extra matching terms, in both locales.
    pub keywords: Vec<String>,
    /// The shortcut shown right-aligned.
    pub hint: Option<String>,
    pub accent: Option<String>,
    pub active: bool,
    pub disabled: bool,
    pub action: PaletteAction,
    platform: Option<String>,
    // Per-frame only. Private fields never enter the keyword cache or action.
    fields: Vec<(AccountField, Vec<u16>)>,
}

impl PaletteCommand {
    fn new(
        id: impl Into<String>,
        section: PaletteSection,
        title: Text,
        action: PaletteAction,
    ) -> Self {
        Self {
            id: id.into(),
            section,
            title,
            keywords: Vec::new(),
            hint: None,
            accent: None,
            active: false,
            disabled: false,
            action,
            platform: None,
            fields: Vec::new(),
        }
    }

    fn keywords(mut self, keywords: &[&str]) -> Self {
        self.keywords = keywords.iter().map(|word| word.to_string()).collect();
        self
    }

    fn hint(mut self, hint: String) -> Self {
        self.hint = Some(hint);
        self
    }

    pub fn detail(&self, locale: Locale, reason: Option<AccountField>) -> Option<String> {
        let verb = match self.action {
            PaletteAction::SwitchToAccount { .. } | PaletteAction::SwitchPersona(_) => {
                "palette.switchTarget"
            }
            // The localized title already says "Open folder".
            PaletteAction::OpenFolder { .. } => return self.platform.clone(),
            _ => return self.hint.clone(),
        };
        let mut parts = Vec::new();
        if let Some(name) = &self.platform {
            parts.push(name.clone());
        }
        if let Some(field) = reason {
            parts.push(translate(
                locale,
                match field {
                    AccountField::DisplayName => "palette.matchName",
                    AccountField::Username => "palette.matchUsername",
                    AccountField::Id => "palette.matchId",
                    AccountField::Note => "palette.matchNote",
                },
            ));
        }
        parts.push(translate(locale, verb));
        Some(parts.join(" · "))
    }
}

#[derive(Debug, Clone)]
pub struct PalettePlatform<'a> {
    pub def: &'a PlatformDef,
    /// None means this list has not been loaded, unlike a known empty list.
    pub accounts: Option<&'a [PlatformAccount]>,
}

/// What the registry reads.
#[derive(Debug, Clone)]
pub struct RegistryInput<'a> {
    pub notes: Option<&'a StringMapStore>,
    pub personas: &'a [Persona],
    pub current_account_id: Option<&'a str>,
    pub enabled_platforms: &'a [PalettePlatform<'a>],
    pub unavailable_platform_ids: &'a BTreeSet<String>,
    pub active_tab: &'a str,
    pub active_tab_usable: bool,
    pub folders: &'a [FolderInfo],
    pub current_folder_id: Option<&'a str>,
    pub bulk_edit_available: bool,
    pub personas_enabled: bool,
    /// An update is ready to install.
    pub update_ready: bool,
    pub view_mode: ViewMode,
    pub is_mac: bool,
}

fn mod_label(is_mac: bool) -> &'static str {
    if is_mac {
        "Cmd"
    } else {
        "Ctrl"
    }
}

fn account_commands(input: &RegistryInput<'_>) -> Vec<PaletteCommand> {
    let mut commands = Vec::new();
    let mut platforms: Vec<_> = input.enabled_platforms.iter().collect();
    platforms.sort_by_key(|p| p.def.id != input.active_tab);
    for platform in platforms {
        let def = platform.def;
        if input.unavailable_platform_ids.contains(&def.id) {
            continue;
        }
        let accounts = platform.accounts.unwrap_or_default();
        let mut names = HashMap::new();
        for account in accounts {
            *names.entry(&account.display_name).or_insert(0) += 1;
        }
        for account in accounts.iter().filter(|a| !a.id.is_empty()) {
            let note = input.notes.map_or("", |notes| notes.get(&account.id));
            let fields = account_fields(account, note);
            let mut title = [&account.display_name, &account.username]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or(&account.id)
                .clone();
            if names[&account.display_name] > 1 {
                let login = if account.username.is_empty() || account.username == title {
                    &account.id
                } else {
                    &account.username
                };
                if *login != title {
                    title.push_str(&format!(" ({login})"));
                }
            }
            let mut command = PaletteCommand::new(
                format!("account:{}:{}", def.id, account.id),
                PaletteSection::Accounts,
                Text::raw(title),
                PaletteAction::SwitchToAccount {
                    platform_id: def.id.clone(),
                    account_id: account.id.clone(),
                },
            );
            command.fields = fields
                .into_iter()
                .filter(|(_, s)| !s.is_empty())
                .map(|(field, s)| (field, utf16(&fold_text(s))))
                .collect();
            command.platform = Some(def.name.clone());
            command.active =
                def.id == input.active_tab && Some(account.id.as_str()) == input.current_account_id;
            commands.push(command);
        }
    }
    if input.personas_enabled {
        for persona in input.personas {
            let mut command = PaletteCommand::new(
                format!("persona:{}", persona.id),
                PaletteSection::Personas,
                Text::raw(persona.name.clone()),
                PaletteAction::SwitchPersona(persona.id.clone()),
            );
            let platforms = persona
                .assignments
                .iter()
                .filter_map(|a| {
                    input
                        .enabled_platforms
                        .iter()
                        .find(|p| p.def.id == a.platform_id)
                        .map(|p| p.def.name.as_str())
                })
                .collect::<Vec<_>>();
            if !platforms.is_empty() {
                command.platform = Some(platforms.join(", "));
            }
            commands.push(command);
        }
    }
    commands
}

fn action_commands(input: &RegistryInput<'_>) -> Vec<PaletteCommand> {
    use PaletteAction as A;
    use PaletteSection::Actions;
    let m = mod_label(input.is_mac);
    let usable = input.active_tab_usable;
    let mut add = PaletteCommand::new(
        "action:add-account",
        Actions,
        Text::key("titlebar.addAccount"),
        A::AddAccount,
    )
    .keywords(&[
        "add account",
        "ajouter un compte",
        "nouveau compte",
        "new account",
    ])
    .hint(format!("{m}+N"));
    add.disabled = !usable;
    let mut refresh = PaletteCommand::new(
        "action:refresh",
        Actions,
        Text::key("titlebar.refresh"),
        A::RefreshAccounts,
    )
    .keywords(&["refresh", "reload", "rafraichir", "actualiser"])
    .hint(format!("{m}+R"));
    refresh.disabled = !usable;
    let view_key = if input.view_mode == ViewMode::Grid {
        "view.list"
    } else {
        "view.grid"
    };
    let mut commands = vec![
        add,
        refresh,
        PaletteCommand::new(
            "action:new-folder",
            Actions,
            Text::key("context.menu.newFolder"),
            A::NewFolder,
        )
        .keywords(&["new folder", "nouveau dossier", "creer dossier"])
        .hint(format!("{m}+Shift+N")),
        PaletteCommand::new(
            "action:toggle-view",
            Actions,
            Text::key(view_key),
            A::ToggleViewMode,
        )
        .keywords(&["view", "grid", "list", "vue", "grille", "liste"])
        .hint(format!("{m}+Shift+L")),
        PaletteCommand::new(
            "action:zoom-reset",
            Actions,
            Text::key("palette.zoomReset"),
            A::ZoomReset,
        )
        .keywords(&["zoom", "scale", "taille", "100%"])
        .hint(format!("{m}+0")),
    ];
    if input.bulk_edit_available {
        commands.push(
            PaletteCommand::new(
                "action:bulk-edit",
                Actions,
                Text::key("bulkEdit.title"),
                A::ToggleBulkEdit,
            )
            .keywords(&["bulk edit", "selection", "edition groupee", "multi"])
            .hint(format!("{m}+E")),
        );
    }
    if input.personas_enabled {
        commands.push(
            PaletteCommand::new(
                "action:personas",
                Actions,
                Text::key("titlebar.personas"),
                A::OpenPersonas,
            )
            .keywords(&["personas", "profiles", "profils"])
            .hint(format!("{m}+Shift+P")),
        );
    }
    if input.update_ready {
        commands.push(
            PaletteCommand::new(
                "action:apply-update",
                Actions,
                Text::key("update.restartToApply"),
                A::ApplyUpdate,
            )
            .keywords(&["update", "mise a jour", "restart", "redemarrer"]),
        );
    }
    commands
}

fn navigation_commands(input: &RegistryInput<'_>) -> Vec<PaletteCommand> {
    use PaletteSection::Navigation;
    let m = mod_label(input.is_mac);
    let mut commands: Vec<PaletteCommand> = input
        .enabled_platforms
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let platform = entry.def;
            let (key, action) = if entry.accounts.is_none()
                && !input.unavailable_platform_ids.contains(&platform.id)
            {
                (
                    "palette.searchPlatform",
                    PaletteAction::SearchPlatform(platform.id.clone()),
                )
            } else {
                (
                    "palette.openTab",
                    PaletteAction::ChangeTab(platform.id.clone()),
                )
            };
            let mut command = PaletteCommand::new(
                format!("nav:tab:{}", platform.id),
                Navigation,
                Text::with(key, [("platform", platform.name.as_str())]),
                action,
            );
            command.keywords = vec![platform.name.clone(), platform.id.clone()];
            command.hint = (index < 9).then(|| format!("{m}+{}", index + 1));
            command.accent = Some(platform.accent.clone());
            command.active = platform.id == input.active_tab;
            command.disabled = input.unavailable_platform_ids.contains(&platform.id);
            command
        })
        .collect();
    for folder in input.folders {
        let Some(platform) = input
            .enabled_platforms
            .iter()
            .find(|p| p.def.id == folder.platform)
        else {
            continue;
        };
        if input.unavailable_platform_ids.contains(&folder.platform) {
            continue;
        }
        let mut command = PaletteCommand::new(
            format!("nav:folder:{}", folder.id),
            Navigation,
            Text::with("palette.openFolder", [("name", folder.name.as_str())]),
            PaletteAction::OpenFolder {
                platform_id: folder.platform.clone(),
                folder_id: folder.id.clone(),
            },
        );
        command.platform = Some(platform.def.name.clone());
        command.keywords = vec![folder.name.clone(), "folder".into(), "dossier".into()];
        commands.push(command);
    }
    if input.current_folder_id.is_some() {
        commands.push(
            PaletteCommand::new(
                "nav:parent",
                Navigation,
                Text::key("palette.backToParent"),
                PaletteAction::NavigateToParent,
            )
            .keywords(&["back", "parent", "retour", "dossier parent"])
            .hint("Alt+\u{2190}".to_string()),
        );
    }
    commands.push(
        PaletteCommand::new(
            "nav:settings",
            Navigation,
            Text::key("titlebar.settings"),
            PaletteAction::ToggleSettings,
        )
        .keywords(&[
            "settings",
            "preferences",
            "parametres",
            "options",
            "reglages",
        ])
        .hint(format!("{m}+,")),
    );
    commands
}

/// Every command: accounts, then actions, then navigation.
pub fn palette_commands(input: &RegistryInput<'_>) -> Vec<PaletteCommand> {
    let mut commands = account_commands(input);
    commands.extend(action_commands(input));
    commands.extend(navigation_commands(input));
    commands
}

// -------------------------------------------------------------- view

/// `EMPTY_QUERY_ACCOUNT_LIMIT`.
pub const EMPTY_QUERY_ACCOUNT_LIMIT: usize = 6;

/// A row of the list: a section header or a command (its index in
/// [`CommandPalette::rows`]' flat order and in the command list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteRow {
    /// Nothing known matches; the platforms still to read may follow.
    NoResults,
    Header(PaletteSection),
    Command {
        index: usize,
        command: usize,
        reason: Option<AccountField>,
    },
}

/// The score of a platform offered only because its accounts are not read yet.
const UNREAD_PLATFORM: i64 = i64::MIN;

/// Alphabetical tie-break: the folded titles, then the raw ones.
fn collate(a: &str, b: &str) -> Ordering {
    fold_text(a).cmp(&fold_text(b)).then_with(|| a.cmp(b))
}

/// The palette state: the query and the highlighted row.
#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    query: String,
    active_index: usize,
    cache: FoldCache,
}

struct Hit {
    index: usize,
    exact: bool,
    score: i64,
    title: String,
    reason: Option<AccountField>,
}

impl CommandPalette {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Typing resets the highlight to the first row.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        if query != self.query {
            self.query = query;
            self.active_index = 0;
        }
    }

    pub fn active_index(&self) -> usize {
        self.active_index
    }

    fn hits(&mut self, commands: &[PaletteCommand], locale: Locale) -> Vec<Hit> {
        let query = utf16(&fold_text(crate::js::trim(&self.query)));
        let mut hits = Vec::new();
        let mut idle_accounts = 0;
        for (index, command) in commands.iter().enumerate() {
            if query.is_empty() {
                if command.section == PaletteSection::Accounts {
                    idle_accounts += 1;
                    if idle_accounts > EMPTY_QUERY_ACCOUNT_LIMIT {
                        continue;
                    }
                }
                hits.push(Hit {
                    index,
                    exact: false,
                    score: 0,
                    title: String::new(),
                    reason: None,
                });
                continue;
            }
            let title = command.title.resolve(locale);
            let mut reason = None;
            let score = if command.fields.is_empty() {
                best_match(&mut self.cache, &query, &title, &command.keywords)
            } else {
                let mut best = None;
                for (field, target) in &command.fields {
                    // Long private notes match the same substring as the
                    // grid. Scattered letters in prose are not a name.
                    if *field == AccountField::Note
                        && !target.windows(query.len()).any(|part| part == query)
                    {
                        continue;
                    }
                    if let Some(score) = score_folded(&query, target) {
                        let penalty = if *field == AccountField::DisplayName {
                            0
                        } else {
                            2
                        };
                        let rank = (query == *target, score - penalty);
                        if Some(rank) > best {
                            best = Some(rank);
                            reason = Some(*field);
                        }
                    }
                }
                best
            };
            let bias = match command.section {
                PaletteSection::Accounts | PaletteSection::Personas => 4,
                PaletteSection::Actions => 2,
                PaletteSection::Navigation => 0,
            };
            let (exact, score) = match score {
                Some((exact, score)) => (exact, score + bias),
                None if matches!(command.action, PaletteAction::SearchPlatform(_)) => {
                    (false, UNREAD_PLATFORM)
                }
                None => continue,
            };
            hits.push(Hit {
                index,
                exact,
                score,
                title,
                reason,
            });
        }
        if !query.is_empty() {
            hits.sort_by(|a, b| {
                (b.exact, b.score)
                    .cmp(&(a.exact, a.score))
                    .then_with(|| collate(&a.title, &b.title))
            });
        }
        hits
    }

    /// Indices into commands, exact matches first.
    pub fn filtered(&mut self, commands: &[PaletteCommand], locale: Locale) -> Vec<usize> {
        self.hits(commands, locale)
            .into_iter()
            .map(|hit| hit.index)
            .collect()
    }

    /// Keep exact results ahead of fuzzy results even when they are in a
    /// later section (e.g. a persona and an account with similar names).
    pub fn rows(&mut self, commands: &[PaletteCommand], locale: Locale) -> Vec<PaletteRow> {
        let hits = self.hits(commands, locale);
        let mut rows = Vec::new();
        if hits.iter().all(|hit| hit.score == UNREAD_PLATFORM) {
            rows.push(PaletteRow::NoResults);
        }
        let mut index = 0;
        let mut previous = None;
        for exact in [true, false] {
            for section in PaletteSection::ORDER {
                for hit in hits
                    .iter()
                    .filter(|h| h.exact == exact && commands[h.index].section == section)
                {
                    if previous != Some(section) {
                        rows.push(PaletteRow::Header(section));
                        previous = Some(section);
                    }
                    rows.push(PaletteRow::Command {
                        index,
                        command: hit.index,
                        reason: hit.reason,
                    });
                    index += 1;
                }
            }
        }
        rows
    }

    /// The commands in row order.
    pub fn flat_commands(&mut self, commands: &[PaletteCommand], locale: Locale) -> Vec<usize> {
        self.rows(commands, locale)
            .into_iter()
            .filter_map(|row| match row {
                PaletteRow::Command { command, .. } => Some(command),
                PaletteRow::Header(_) | PaletteRow::NoResults => None,
            })
            .collect()
    }

    /// Moves the highlight, wrapping around.
    pub fn move_active(&mut self, delta: i64, count: usize) {
        if count == 0 {
            return;
        }
        let count = count as i64;
        self.active_index = (((self.active_index as i64 + delta) % count + count) % count) as usize;
    }

    /// Home with an empty query.
    pub fn home(&mut self) {
        if self.query.is_empty() {
            self.active_index = 0;
        }
    }

    /// End with an empty query.
    pub fn end(&mut self, count: usize) {
        if self.query.is_empty() {
            self.active_index = count.saturating_sub(1);
        }
    }

    /// Enter: the highlighted command's action, `None` when there is none or
    /// it is disabled. The caller closes the palette first, then runs it.
    pub fn enter(&mut self, commands: &[PaletteCommand], locale: Locale) -> Option<PaletteAction> {
        let flat = self.flat_commands(commands, locale);
        let command = &commands[*flat.get(self.active_index)?];
        run_command(command)
    }
}

/// The action of a command, nothing for a disabled one.
pub fn run_command(command: &PaletteCommand) -> Option<PaletteAction> {
    (!command.disabled).then(|| command.action.clone())
}

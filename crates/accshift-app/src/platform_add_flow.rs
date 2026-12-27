//! The add-account flow controller.
//!
//! [`crate::accounts::loading::AccountLoading`] starts a setup and reports it
//! as `LoadingEvent::AddFlowStarted`; this controller then polls it every
//! 1.5 s through the platform adapter, draws the pending card and its card
//! extension, and ends it on ready, failure or cancel. Polls, cancels,
//! telemetry and the profile prime run on [`Jobs`]; what the app must do in
//! return comes back as [`AddFlowEvent`]s.

use crate::accounts::loader::LoadOptions;
use crate::accounts::profile_cache::{CacheWrite, ProfileCaches};
use crate::accounts::{Toast, ToastKind};
use crate::error::{BackendError, BackendResult};
use crate::i18n::Locale;
use crate::jobs::{Jobs, Pending, Poll};
use crate::platforms::card::{CardChip, CardLink, CardSection, ChipTone};
use crate::platforms::generic::GenericConfig;
use crate::platforms::{AddFlowState, AddFlowStatus, PlatformAccount, PlatformRegistry};
use crate::stores::ClientStores;
use crate::text::Text;
use crate::time::Clock;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The wait between two status polls of a setup.
pub const POLL_DELAY: Duration = Duration::from_millis(1500);

/// The texts a setup shows, each an i18n key per platform ([`setup_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupKey {
    PendingLabel,
    WaitingForClient,
    WaitingForLogin,
    Detected,
    Connected,
    Ready,
    ReadyWithProfile,
    Failed,
    FailedMessage,
}

impl SetupKey {
    fn suffix(self) -> &'static str {
        match self {
            SetupKey::PendingLabel => "PendingLabel",
            SetupKey::WaitingForClient => "WaitingForClient",
            SetupKey::WaitingForLogin => "WaitingForLogin",
            SetupKey::Detected => "Detected",
            SetupKey::Connected => "Connected",
            SetupKey::Ready => "Ready",
            SetupKey::ReadyWithProfile => "ReadyWithProfile",
            SetupKey::Failed => "Failed",
            SetupKey::FailedMessage => "FailedMessage",
        }
    }
}

/// The i18n key `<prefix>.setup<Kind>`, battle-net under `battlenet`.
pub fn setup_key(platform_id: &str, kind: SetupKey) -> String {
    let prefix = match platform_id {
        "battle-net" => "battlenet",
        other => other,
    };
    format!("{prefix}.setup{}", kind.suffix())
}

/// The setup in progress: its platform and last status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddFlowEntry {
    pub platform_id: String,
    pub status: AddFlowStatus,
    pub reconnect_id: Option<String>,
    /// The name of a platform without texts of its own, as every one from a
    /// user descriptor: the shared `platform.setup*` texts name it.
    pub shared_texts: Option<String>,
}

impl AddFlowEntry {
    fn text(&self, kind: SetupKey) -> Text {
        match &self.shared_texts {
            Some(name) => Text::with(self.key(kind), [("platform", name.as_str())]),
            None => Text::key(self.key(kind)),
        }
    }

    fn key(&self, kind: SetupKey) -> String {
        match self.shared_texts {
            // What to do in that launcher, or not to do, that no other asks for.
            Some(_)
                if matches!(
                    self.platform_id.as_str(),
                    "rockstar" | "chatgpt" | "claude" | "antigravity"
                ) && kind == SetupKey::WaitingForLogin =>
            {
                setup_key(&self.platform_id, kind)
            }
            // The games of one publisher sign in the same way.
            Some(_)
                if matches!(
                    self.platform_id.as_str(),
                    "genshin" | "starrail" | "zenless" | "petitplanet"
                ) && kind == SetupKey::WaitingForLogin =>
            {
                setup_key("hoyoverse", kind)
            }
            Some(_) => setup_key("platform", kind),
            None => setup_key(&self.platform_id, kind),
        }
    }
}

/// What the flow reads from the app: the active tab, the open folder and
/// whether a search is on.
#[derive(Debug, Clone, Copy)]
pub struct AddFlowView<'a> {
    pub active_tab: &'a str,
    pub current_folder_id: Option<&'a str>,
    pub is_searching: bool,
}

/// What the flow needs to run its jobs.
pub struct AddFlowContext<'a> {
    pub jobs: &'a Jobs,
    pub registry: &'a PlatformRegistry,
    pub view: AddFlowView<'a>,
    /// The profile caches the account loader uses, for the profile fetch
    /// right after an add.
    pub caches: &'a Arc<ProfileCaches>,
    pub clock: &'a Clock,
    pub now: Instant,
}

/// What the app does in return.
#[derive(Debug, Clone, PartialEq)]
pub enum AddFlowEvent {
    /// Show a toast.
    Toast(Toast),
    /// Show one that stays until the user takes it down.
    StickyToast(Toast),
    /// Reload the accounts of the active tab.
    LoadAccounts(LoadOptions),
    /// An account was added: the app opens the rename prompt.
    AccountAdded {
        platform_id: String,
        account_id: String,
        display_name: Option<String>,
    },
}

/// The placeholder card of the setup. Texts resolve at draw time; [`PendingSetupAccount::to_account`] gives the card's account.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingSetupAccount {
    pub id: String,
    pub display_name: Text,
    pub username: Text,
}

impl PendingSetupAccount {
    pub fn to_account(&self, locale: Locale) -> PlatformAccount {
        PlatformAccount {
            id: self.id.clone(),
            display_name: self.display_name.resolve(locale),
            username: self.username.resolve(locale),
            last_login_at_sec: None,
            previous_session: false,
        }
    }
}

/// What a chip of the setup card does when clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupChipAction {
    /// Ask the client for the current setup status without restarting it.
    Resume,
    /// The red Close chip: [`PlatformAddFlow::cancel`].
    Cancel,
    /// Roblox's "Copy code": put the quick login code on the clipboard.
    CopyCode(String),
}

/// The extension of the setup card: its sections and which chips act.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SetupExtension {
    pub sections: Vec<CardSection>,
    /// `((section, chip), action)` for the chips that act on a click.
    pub chip_actions: Vec<((usize, usize), SetupChipAction)>,
}

impl SetupExtension {
    /// The action of chip `chip` in section `section`, if it has one.
    pub fn chip_action(&self, section: usize, chip: usize) -> Option<&SetupChipAction> {
        self.chip_actions
            .iter()
            .find(|(at, _)| *at == (section, chip))
            .map(|(_, action)| action)
    }
}

type PrimeJob = Pending<(String, Vec<CacheWrite>)>;

/// The flow: at most one setup at a time, its poll, its cancel and the
/// profile fetches after an add.
#[derive(Default)]
pub struct PlatformAddFlow {
    flow: Option<AddFlowEntry>,
    poll_deadline: Option<Instant>,
    /// The setup id the poll was sent for, and its answer.
    poll: Option<(String, Pending<BackendResult<AddFlowStatus>>)>,
    /// The flow being cancelled, and the cancel's answer.
    cancel: Option<(AddFlowEntry, Pending<BackendResult<()>>)>,
    primes: Vec<PrimeJob>,
    events: Vec<AddFlowEvent>,
}

impl PlatformAddFlow {
    pub fn new() -> Self {
        Self::default()
    }

    /// The setup in progress.
    pub fn flow(&self) -> Option<&AddFlowEntry> {
        self.flow.as_ref()
    }

    /// The `add_flow_active` flag `AccountLoading::handle_add_account_click`
    /// takes.
    pub fn is_active(&self) -> bool {
        self.flow.is_some()
    }

    /// The cancel of a setup still holds its launcher.
    pub fn is_cancelling(&self) -> bool {
        self.cancel.is_some()
    }

    /// Jobs in flight.
    pub fn is_busy(&self) -> bool {
        self.poll.is_some() || self.cancel.is_some() || !self.primes.is_empty()
    }

    /// When [`Self::tick`] next has work.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.poll_deadline
    }

    /// Stops the poll timer.
    pub fn clear_timer(&mut self) {
        self.poll_deadline = None;
    }

    /// Stops the timer and forgets the setup.
    pub fn stop(&mut self) {
        self.clear_timer();
        self.flow = None;
    }

    fn schedule_poll(&mut self, now: Instant) {
        self.poll_deadline = Some(now + POLL_DELAY);
    }

    /// A setup the account loader just began.
    pub fn start(&mut self, ctx: &AddFlowContext<'_>, platform_id: &str, status: AddFlowStatus) {
        let reconnect_id = status
            .account_id
            .clone()
            .filter(|_| platform_id == "roblox" && status.state == "waiting_for_login");
        if reconnect_id.is_none() {
            track(ctx.jobs, platform_id, |backend, id| {
                backend.telemetry_track_account_add_started(id)
            });
        }
        self.flow = Some(AddFlowEntry {
            platform_id: platform_id.to_string(),
            status: status.clone(),
            reconnect_id,
            shared_texts: ctx
                .registry
                .definition(platform_id)
                .filter(|def| def.user_provided || GenericConfig::uses_shared_texts(&def.id))
                .map(|def| def.name.clone()),
        });
        match status.state() {
            // Some setups finish at once (Discord adopting the session).
            AddFlowState::Ready => self.handle_ready(ctx, platform_id, &status),
            AddFlowState::Failed => report_add_failure(ctx.jobs, platform_id),
            _ => self.schedule_poll(ctx.now),
        }
    }

    /// Asks the adapter for the setup's status now. Ends the flow when its platform has no
    /// adapter.
    pub fn poll_now(&mut self, ctx: &AddFlowContext<'_>) {
        if self.poll.is_some() || self.cancel.is_some() {
            return;
        }
        self.clear_timer();
        let Some(current) = self.flow.clone() else {
            self.stop();
            return;
        };
        let Some(adapter) = ctx.registry.adapter(&current.platform_id) else {
            self.stop();
            return;
        };
        let setup_id = current.status.setup_id.clone();
        let id = setup_id.clone();
        self.poll = Some((
            setup_id,
            ctx.jobs.run(move |backend| {
                adapter.poll_setup(backend, &id, current.reconnect_id.as_deref())
            }),
        ));
    }

    /// The answer of a poll: the next status, or the failure.
    fn apply_poll(
        &mut self,
        ctx: &AddFlowContext<'_>,
        setup_id: &str,
        result: BackendResult<AddFlowStatus>,
    ) {
        let Some(flow) = self.flow.as_mut() else {
            return;
        };
        if flow.status.setup_id != setup_id {
            return;
        }
        let platform_id = flow.platform_id.clone();
        match result {
            Ok(next) => {
                flow.status = next.clone();
                match next.state() {
                    AddFlowState::Ready => self.handle_ready(ctx, &platform_id, &next),
                    AddFlowState::Failed => {
                        if flow.reconnect_id.is_none() {
                            report_add_failure(ctx.jobs, &platform_id)
                        }
                    }
                    _ => self.schedule_poll(ctx.now),
                }
            }
            Err(error) => {
                if flow.reconnect_id.is_none() {
                    report_add_failure(ctx.jobs, &platform_id);
                } else {
                    flow.status.account_display_name = None;
                }
                flow.status.state = "failed".to_string();
                flow.status.error_message = Some(error.message);
            }
        }
    }

    /// The account is added: telemetry, the profile fetch, a reload of the
    /// tab, the toast, then the rename prompt.
    fn handle_ready(
        &mut self,
        ctx: &AddFlowContext<'_>,
        platform_id: &str,
        status: &AddFlowStatus,
    ) {
        let Some(flow) = self.flow.clone() else {
            return;
        };
        let reconnect = flow.reconnect_id.is_some();
        if status.already_listed && !reconnect {
            return self.handle_already_listed(ctx, platform_id, status);
        }
        if !reconnect {
            track(ctx.jobs, platform_id, |backend, id| {
                backend.telemetry_track_account_added(id)
            });
        }
        let adapter = ctx.registry.adapter(platform_id);
        let prime = ctx
            .registry
            .definition(platform_id)
            .is_some_and(|def| def.capabilities.prime_profile_after_add);
        if let (true, Some(adapter), Some(account_id)) =
            (prime, adapter.clone(), status.account_id.clone())
        {
            let caches = Arc::clone(ctx.caches);
            let clock = ctx.clock.clone();
            let id = platform_id.to_string();
            self.primes.push(ctx.jobs.run(move |backend| {
                let fetched =
                    caches.profile_info(&adapter, backend, &account_id, &|| clock.now_ms());
                (id, fetched.writes)
            }));
        }
        self.reload_shown(ctx, platform_id);
        let text = match status.account_display_name.as_deref() {
            _ if reconnect => Text::key("session.reconnected"),
            Some(profile) if !profile.is_empty() => {
                Text::with(flow.key(SetupKey::ReadyWithProfile), [("profile", profile)])
            }
            _ => flow.text(SetupKey::Ready),
        };
        self.events
            .push(AddFlowEvent::Toast(Toast::new(text, ToastKind::Default)));
        self.stop();
        if let (Some(adapter), Some(account_id)) = (adapter, status.account_id.as_deref()) {
            if adapter.supports_account_labels() && !account_id.is_empty() {
                self.events.push(AddFlowEvent::AccountAdded {
                    platform_id: platform_id.to_string(),
                    account_id: account_id.to_string(),
                    display_name: status.account_display_name.clone(),
                });
            }
        }
    }

    /// The setup ended on an account of the list: nothing was added and nothing
    /// is renamed. The toast stays until it is read, for a user still in the
    /// browser that signed in to that account by itself.
    fn handle_already_listed(
        &mut self,
        ctx: &AddFlowContext<'_>,
        platform_id: &str,
        status: &AddFlowStatus,
    ) {
        self.reload_shown(ctx, platform_id);
        let name = status.account_display_name.as_deref();
        let name = name.or(status.account_id.as_deref()).unwrap_or_default();
        let text = Text::with("platform.setupAlreadyListed", [("profile", name)]);
        self.events
            .push(AddFlowEvent::StickyToast(Toast::new(text, ToastKind::Info)));
        self.stop();
    }

    fn reload_shown(&mut self, ctx: &AddFlowContext<'_>, platform_id: &str) {
        if ctx.view.active_tab == platform_id {
            self.events.push(AddFlowEvent::LoadAccounts(LoadOptions {
                silent: true,
                ..LoadOptions::default()
            }));
        }
    }

    /// Cancels the setup. The poll timer stops at once, so no poll races the
    /// cancel.
    pub fn cancel(&mut self, ctx: &AddFlowContext<'_>) {
        let Some(current) = self.flow.clone() else {
            self.stop();
            return;
        };
        // A repeat while the first cancel runs (Escape, then a tab change)
        // is the same walk away: counted once.
        if self.cancel.is_some() {
            return;
        }
        // Counted whether or not the adapter has anything to cancel: the
        // funnel measures the user walking away.
        if current.reconnect_id.is_none() {
            track(ctx.jobs, &current.platform_id, |backend, id| {
                backend.telemetry_track_account_add_cancelled(id)
            });
        }
        let Some(adapter) = ctx.registry.adapter(&current.platform_id) else {
            self.stop();
            return;
        };
        self.clear_timer();
        let setup_id = current.status.setup_id.clone();
        self.cancel = Some((
            current,
            ctx.jobs
                .run(move |backend| adapter.cancel_add_flow(backend, &setup_id)),
        ));
    }

    /// A switch, a back navigation or a palette jump on the flow's platform drops it, unless the target is
    /// the setup account itself.
    pub fn cancel_if_conflicting(
        &mut self,
        ctx: &AddFlowContext<'_>,
        target_platform_id: &str,
        target_account_id: Option<&str>,
    ) {
        let Some(current) = self.flow.as_ref() else {
            return;
        };
        if current.platform_id != target_platform_id {
            return;
        }
        if target_account_id.is_some_and(|id| !id.is_empty() && current.status.setup_id == id) {
            return;
        }
        self.cancel(ctx);
    }

    fn apply_cancel(
        &mut self,
        ctx: &AddFlowContext<'_>,
        entry: AddFlowEntry,
        result: BackendResult<()>,
    ) {
        if let Err(BackendError { message, .. }) = result {
            self.events.push(AddFlowEvent::Toast(Toast::new(
                Text::with("toast.addAccountCancelFailed", [("error", message)]),
                ToastKind::Default,
            )));
        }

        self.stop();
        if ctx.view.active_tab == entry.platform_id {
            self.events.push(AddFlowEvent::LoadAccounts(LoadOptions {
                silent: true,
                ..LoadOptions::default()
            }));
        }
    }

    /// One frame: applies finished polls, cancels and primes, then sends the
    /// next poll when due.
    pub fn tick(
        &mut self,
        ctx: &AddFlowContext<'_>,
        stores: &mut ClientStores,
    ) -> Vec<AddFlowEvent> {
        if let Some((setup_id, pending)) = self.poll.as_mut() {
            let answer = match pending.poll() {
                Poll::Waiting => None,
                Poll::Ready(result) => Some(result),
                Poll::Gone => Some(Err(BackendError::new("Setup status check stopped"))),
            };
            if let Some(result) = answer {
                let setup_id = setup_id.clone();
                self.poll = None;
                self.apply_poll(ctx, &setup_id, result);
            }
        }
        if let Some((_, pending)) = self.cancel.as_mut() {
            let answer = match pending.poll() {
                Poll::Waiting => None,
                Poll::Ready(result) => Some(result),
                Poll::Gone => Some(Ok(())),
            };
            if let Some(result) = answer {
                if let Some((entry, _)) = self.cancel.take() {
                    self.apply_cancel(ctx, entry, result);
                }
            }
        }
        let caches = ctx.caches;
        self.primes.retain_mut(|pending| match pending.poll() {
            Poll::Waiting => true,
            Poll::Ready((platform_id, writes)) => {
                caches.apply_writes(&platform_id, stores.storage_mut(), writes);
                false
            }
            Poll::Gone => false,
        });
        if self.poll_deadline.is_some_and(|due| ctx.now >= due) && self.poll.is_none() {
            self.poll_now(ctx);
        }
        std::mem::take(&mut self.events)
    }

    // ------------------------------------------------------------ views

    fn shown_on(&self, view: &AddFlowView<'_>) -> Option<&AddFlowEntry> {
        let flow = self.flow.as_ref()?;
        if view.active_tab != flow.platform_id {
            return None;
        }
        if view.is_searching || view.current_folder_id.is_some_and(|id| !id.is_empty()) {
            return None;
        }
        Some(flow)
    }

    /// The placeholder card at the root of the flow's tab, until the setup
    /// is ready.
    pub fn pending_setup_account(&self, view: &AddFlowView<'_>) -> Option<PendingSetupAccount> {
        let flow = self.shown_on(view)?;
        if flow.status.state() == AddFlowState::Ready {
            return None;
        }
        let setup_id = crate::js::trim(&flow.status.setup_id);
        if setup_id.is_empty() {
            return None;
        }
        let detected = crate::js::trim(
            flow.status
                .account_display_name
                .as_deref()
                .unwrap_or_default(),
        );
        let (display_name, username) = if detected.is_empty() {
            (
                Text::key("platform.newAccountPending"),
                pending_username(flow),
            )
        } else if flow.platform_id == "riot" {
            let status = match flow.status.state() {
                AddFlowState::Capturing => "riot.setupCapturing",
                AddFlowState::Busy => "platform.setupBusy",
                AddFlowState::Failed => "riot.setupFailed",
                AddFlowState::WaitingForClient => "riot.setupWaitingForClient",
                _ if flow.status.error_message.as_deref()
                    == Some(accshift_core::platforms::RIOT_SETUP_NOT_PERSISTED) =>
                {
                    "riot.setupNotPersisted"
                }
                _ => "riot.setupDetected",
            };
            (Text::raw(detected), Text::key(status))
        } else {
            (Text::raw(detected), flow.text(SetupKey::Connected))
        };
        Some(PendingSetupAccount {
            id: setup_id.to_string(),
            display_name,
            username,
        })
    }

    /// The id of the placeholder card, when it shows.
    pub fn pending_setup_account_id(&self, view: &AddFlowView<'_>) -> Option<String> {
        self.pending_setup_account(view).map(|pending| pending.id)
    }

    /// The setup id when the flow belongs to the active tab.
    pub fn active_platform_setup_id(&self, active_tab: &str) -> Option<&str> {
        self.flow
            .as_ref()
            .filter(|flow| flow.platform_id == active_tab)
            .map(|flow| flow.status.setup_id.as_str())
    }

    /// The setup card stays expanded until the setup is ready.
    pub fn is_forced_open(&self, active_tab: &str, account_id: &str) -> bool {
        self.flow.as_ref().is_some_and(|flow| {
            flow.platform_id == active_tab
                && flow.status.setup_id == account_id
                && flow.status.state() != AddFlowState::Ready
        })
    }

    /// The extension of the setup card `account_id`. `locale` resolves the
    /// plain `lines`, which the card model keeps as strings.
    pub fn setup_extension_content(
        &self,
        account_id: &str,
        locale: Locale,
    ) -> Option<SetupExtension> {
        let flow = self.flow.as_ref()?;
        let setup_id = crate::js::trim(&flow.status.setup_id);
        if setup_id.is_empty() || setup_id != account_id {
            return None;
        }
        Some(setup_extension(flow, locale)).flatten()
    }
}

/// What a setup says while the launcher has yet to close. It ends by itself
/// once it did.
fn close_launcher_text(entry: &AddFlowEntry) -> Option<Text> {
    crate::platforms::generic::still_running_text(
        "platform.setupCloseLauncher",
        entry.status.error_message.as_deref()?,
    )
    .filter(|_| entry.status.state() == AddFlowState::WaitingForLogin)
}

/// The one line the card shows while nothing is detected.
fn pending_username(entry: &AddFlowEntry) -> Text {
    if let Some(text) = close_launcher_text(entry) {
        text
    } else if entry.status.error_message.as_deref()
        == Some(accshift_core::platforms::RECONNECT_UNVERIFIED)
    {
        Text::key("session.reconnectRefused")
    } else if entry.status.state() == AddFlowState::Busy {
        Text::key("platform.setupBusy")
    } else {
        entry.text(SetupKey::WaitingForLogin)
    }
}

fn track(jobs: &Jobs, platform_id: &str, call: fn(&dyn crate::Backend, &str) -> BackendResult<()>) {
    // Fire and forget: the mock and an unconsented backend refuse, nobody
    // cares.
    let id = platform_id.to_string();
    drop(jobs.run(move |backend| {
        let _ = call(backend, &id);
    }));
}

/// Counts a failed add. The adapters report a message, not a typed kind, so
/// the code is `other`.
fn report_add_failure(jobs: &Jobs, platform_id: &str) {
    let id = platform_id.to_string();
    drop(jobs.run(move |backend| {
        let _ = backend.telemetry_track_operation_failed("account_add", "other", Some(&id));
    }));
}

fn section_text(text: Text, loading: bool) -> CardSection {
    CardSection {
        text: Some(text),
        loading,
        ..CardSection::default()
    }
}

fn section_lines(lines: Vec<String>) -> CardSection {
    CardSection {
        lines,
        ..CardSection::default()
    }
}

fn failed_section(flow: &AddFlowEntry, text: Text) -> CardSection {
    CardSection {
        title: Some(flow.text(SetupKey::Failed)),
        text: Some(text),
        ..CardSection::default()
    }
}

/// The section naming the account the setup detected, `None` before.
fn detected_section(flow: &AddFlowEntry, display: &str) -> Option<CardSection> {
    // Riot has its own pending section. Detection alone cannot confirm
    // that the session will survive a restart.
    if display.is_empty() || flow.platform_id == "riot" {
        return None;
    }
    Some(CardSection {
        title: Some(flow.text(SetupKey::Detected)),
        text: Some(Text::raw(display)),
        chips: vec![CardChip {
            text: flow.text(SetupKey::Connected),
            tone: ChipTone::Green,
        }],
        ..CardSection::default()
    })
}

fn close_chip() -> CardChip {
    CardChip {
        text: Text::key("common.close"),
        tone: ChipTone::Red,
    }
}

/// The section under a failure: the error line when there is one, and the
/// Close chip.
fn close_section(error: &str) -> CardSection {
    CardSection {
        lines: if error.is_empty() {
            Vec::new()
        } else {
            vec![error.to_string()]
        },
        chips: vec![close_chip()],
        ..CardSection::default()
    }
}

/// The Roblox quick login section: the link, the Quick Login chip and,
/// once the code is known, the chip that copies it.
fn roblox_quick_login(
    code: &str,
    actions: &mut Vec<((usize, usize), SetupChipAction)>,
) -> CardSection {
    let mut chips = vec![CardChip {
        text: Text::raw("Quick Login"),
        tone: ChipTone::Green,
    }];
    if !code.is_empty() {
        actions.push(((0, 1), SetupChipAction::CopyCode(code.to_string())));
        chips.push(CardChip {
            text: Text::key("roblox.copyCode"),
            tone: ChipTone::Slate,
        });
    }
    CardSection {
        link: Some(CardLink {
            label: Text::raw("roblox.com/quick-login"),
            url: "https://www.roblox.com/crossdevicelogin/ConfirmCode".to_string(),
        }),
        chips,
        loading: true,
        ..CardSection::default()
    }
}

fn setup_extension(flow: &AddFlowEntry, locale: Locale) -> Option<SetupExtension> {
    let platform = flow.platform_id.as_str();
    let display = crate::js::trim(
        flow.status
            .account_display_name
            .as_deref()
            .unwrap_or_default(),
    );
    let error = crate::js::trim(flow.status.error_message.as_deref().unwrap_or_default());
    let detected = detected_section(flow, display);
    let line = |key: &str| Text::key(key).resolve(locale);
    let mut actions = Vec::new();

    let sections: Vec<CardSection> = match (platform, flow.status.state()) {
        // Before the per-platform arms: the cross-process lock is not a
        // platform concern. Non-terminal, so the spinner stays on.
        (_, AddFlowState::Busy) => {
            std::iter::once(section_text(Text::key("platform.setupBusy"), true))
                .chain(detected)
                .collect()
        }
        (_, AddFlowState::Ready) => return None,
        ("roblox", AddFlowState::Failed) => {
            actions.push(((1, 0), SetupChipAction::Cancel));
            let text = if error == accshift_core::platforms::RECONNECT_UNVERIFIED {
                Text::key("session.reconnectRefused")
            } else if error.is_empty() {
                Text::key("roblox.setupFailedMessage")
            } else {
                Text::raw(error)
            };
            vec![
                failed_section(flow, text),
                CardSection {
                    chips: vec![close_chip()],
                    ..CardSection::default()
                },
            ]
        }
        (_, AddFlowState::Failed) => {
            actions.push(((1, 0), SetupChipAction::Cancel));
            vec![
                failed_section(flow, flow.text(SetupKey::FailedMessage)),
                close_section(error),
            ]
        }
        ("riot", AddFlowState::Capturing) => {
            vec![section_text(Text::key("riot.setupCapturing"), true)]
        }
        ("riot", state) => {
            let text = if state == AddFlowState::WaitingForClient {
                Text::key("riot.setupWaitingForClient")
            } else if error == accshift_core::platforms::RIOT_SETUP_NOT_PERSISTED {
                Text::key("riot.setupNotPersisted")
            } else if !error.is_empty() {
                Text::raw(error)
            } else if !display.is_empty() {
                Text::key("riot.setupAwaitingSession")
            } else {
                Text::key("riot.setupSignInAndStay")
            };
            actions.push(((1, 0), SetupChipAction::Resume));
            actions.push(((1, 1), SetupChipAction::Cancel));
            vec![
                section_text(text, error.is_empty()),
                CardSection {
                    title: (!display.is_empty()).then(|| Text::key("riot.setupDetected")),
                    text: (!display.is_empty()).then(|| Text::raw(display)),
                    chips: vec![
                        CardChip {
                            text: Text::key("riot.setupResume"),
                            tone: ChipTone::Blue,
                        },
                        CardChip {
                            text: Text::key("common.cancel"),
                            tone: ChipTone::Slate,
                        },
                    ],
                    ..CardSection::default()
                },
            ]
        }
        ("roblox", _) => vec![roblox_quick_login(display, &mut actions)],
        _ if close_launcher_text(flow).is_some() => close_launcher_text(flow)
            .map(|text| section_text(text, true))
            .into_iter()
            .chain(detected)
            .collect(),
        (_, AddFlowState::WaitingForClient) => {
            vec![section_text(flow.text(SetupKey::WaitingForClient), true)]
        }
        ("battle-net", _) => std::iter::once(section_text(
            Text::key("battlenet.setupWaitingForLogin"),
            true,
        ))
        .chain(detected)
        .chain(std::iter::once(section_lines(vec![line(
            "battlenet.setupKeepMeLoggedIn",
        )])))
        .collect(),
        _ => std::iter::once(section_text(flow.text(SetupKey::WaitingForLogin), true))
            .chain(detected)
            .collect(),
    };
    Some(SetupExtension {
        sections,
        chip_actions: actions,
    })
}

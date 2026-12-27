//! What the UI asks of the loading: loads, refresh, add, switch and priming.

use super::*;
use accshift_core::platforms::steam::switch_params::CloseGame;

impl AccountLoading {
    /// Loads the active tab's accounts. False when the tab is not usable or
    /// has no adapter.
    pub fn load_accounts(&mut self, ctx: &mut LoadingContext<'_>, options: LoadOptions) -> bool {
        let Some((adapter, ticket)) = self.begin_load(ctx, options) else {
            return false;
        };
        self.spawn_load(ctx, adapter, ticket);
        true
    }

    /// Attaches a startup snapshot started before boot finished so it lands
    /// through the same ticket, events, warnings and error path as
    /// [`Self::load_accounts`].
    pub fn attach_load(
        &mut self,
        ctx: &mut LoadingContext<'_>,
        options: LoadOptions,
        pending: Pending<BackendResult<StartupSnapshot>>,
    ) -> bool {
        let Some((_adapter, ticket)) = self.begin_load(ctx, options) else {
            return false;
        };
        self.loads.push((ticket, pending));
        true
    }

    fn begin_load(
        &mut self,
        ctx: &mut LoadingContext<'_>,
        options: LoadOptions,
    ) -> Option<(Arc<PlatformAdapter>, LoadTicket)> {
        if !is_platform_usable(ctx.registry, ctx.active_tab, ctx.runtime_os) {
            return None;
        }
        let adapter = ctx.adapter()?;
        self.loader.set_adapter(Some(adapter.id().to_string()));
        let caches = Arc::clone(&self.caches);
        let hooks = AdapterHooks {
            adapter: &adapter,
            stores: ctx.stores,
            caches: &caches,
            expiry: self.expiry(ctx),
        };
        let ticket = self.loader.begin_load(&hooks, options);
        Some((adapter, ticket))
    }

    pub(super) fn spawn_load(
        &mut self,
        ctx: &LoadingContext<'_>,
        adapter: Arc<PlatformAdapter>,
        ticket: LoadTicket,
    ) {
        let pending = ctx
            .jobs
            .run(move |backend| adapter.startup_snapshot(backend));
        self.loads.push((ticket, pending));
    }

    /// Accounts of any platform, not just the active tab (personas, deep
    /// links). `None` for an unknown platform.
    pub fn load_platform_accounts(
        jobs: &Jobs,
        registry: &PlatformRegistry,
        platform_id: &str,
    ) -> Option<Pending<BackendResult<Vec<PlatformAccount>>>> {
        let adapter = registry.adapter(platform_id)?;
        Some(jobs.run(move |backend| adapter.load_accounts(backend)))
    }

    /// The same read when nobody asked for it: a failure leaves the support
    /// diagnostic of the last one the user met.
    pub fn load_platform_accounts_quietly(
        jobs: &Jobs,
        registry: &PlatformRegistry,
        platform_id: &str,
    ) -> Option<Pending<BackendResult<Vec<PlatformAccount>>>> {
        let adapter = registry.adapter(platform_id)?;
        Some(jobs.run(move |backend| {
            crate::backend::without_diagnostic(|| adapter.load_accounts(backend))
        }))
    }

    /// The refresh button: a visible reload that checks bans.
    pub fn handle_refresh_click(&mut self, ctx: &mut LoadingContext<'_>) -> bool {
        self.load_accounts(
            ctx,
            LoadOptions {
                silent: false,
                show_refreshed_toast: true,
                force_refresh: false,
                check_bans: true,
                defer_background: true,
            },
        )
    }

    /// The add button. `add_flow_active` is whether an add flow is already
    /// running, `close_game` whether the user agreed to quit the running
    /// Steam game.
    pub fn handle_add_account_click(
        &mut self,
        ctx: &mut LoadingContext<'_>,
        add_flow_active: bool,
        close_game: CloseGame,
    ) -> bool {
        self.start_setup(ctx, add_flow_active, None, close_game)
    }

    pub fn start_setup(
        &mut self,
        ctx: &mut LoadingContext<'_>,
        add_flow_active: bool,
        roblox_reconnect_id: Option<String>,
        close_game: CloseGame,
    ) -> bool {
        if !is_platform_usable(ctx.registry, ctx.active_tab, ctx.runtime_os)
            || (roblox_reconnect_id.is_some() && ctx.active_tab != "roblox")
            || !self.adds.is_empty()
            || self.loader.adding()
            || add_flow_active
        {
            return false;
        }
        let Some(adapter) = ctx.adapter() else {
            return false;
        };
        let Some(mut ticket) = self.loader.begin_add() else {
            return false;
        };
        let settings = ctx.stores.settings().clone();
        ticket.roblox_reconnect_id = roblox_reconnect_id.clone();
        let pending = ctx.jobs.run(move |backend| match roblox_reconnect_id {
            Some(id) => adapter.reconnect_roblox(backend, &id),
            None => adapter.add_account(backend, &settings, &close_game),
        });
        self.adds.push((ticket, pending));
        true
    }

    /// Starts a switch: false when a persona switch runs, a switch is
    /// already running or there is no adapter. The result arrives as
    /// [`LoadingEvent::SwitchFinished`]. `close_game`: the user agreed to
    /// close the running Steam game.
    pub fn handle_account_switch(
        &mut self,
        ctx: &mut LoadingContext<'_>,
        account: &PlatformAccount,
        persona_switching: bool,
        close_game: CloseGame,
    ) -> bool {
        if persona_switching || !self.switches.is_empty() {
            return false;
        }
        let Some(adapter) = ctx.adapter() else {
            return false;
        };
        let Some(mut ticket) = self.loader.begin_switch(account) else {
            return false;
        };
        if let Some(def) = ctx.registry.definition(&ticket.platform_id) {
            ticket.platform_name.clone_from(&def.name);
        }
        if adapter.session_expired(&account.id) {
            // The switch still runs; the launcher will ask for a sign-in.
            self.notices.push(Toast::new(
                Text::key(crate::platforms::riot::SESSION_EXPIRED_NOTICE_KEY),
                ToastKind::Info,
            ));
        }
        let settings = ctx.stores.settings().clone();
        let target = account.clone();
        let origin = Arc::clone(&adapter);
        let pending = ctx
            .jobs
            .run(move |backend| adapter.switch_account(backend, &target, &settings, &close_game));
        self.switches.push((ticket, origin, pending));
        true
    }

    /// Feeds the priming of the accounts on screen: call every frame.
    pub fn track_priming(&mut self, ctx: &LoadingContext<'_>, grid_hidden: bool) {
        if ctx.adapter().is_none() {
            self.priming.reset();
            return;
        }
        if self.loader.loading() || grid_hidden || ctx.visible_ids.is_empty() {
            self.priming.pause();
            return;
        }
        self.priming
            .process_visible(ctx.visible_ids, ctx.active_tab, ctx.is_searching, ctx.now);
    }
}

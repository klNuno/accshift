// The "Switch account" action, without the Stream Deck SDK: the plugin
// entry point hands it the SDK's action objects, the tests hand it fakes.
//
// Settings of a key: { platform, accountId, accountName, avatarPath }.

import { errorKey } from "./accshift.js";
import { CliError } from "./cli-output.js";
import { translate } from "./i18n.js";
import { keyImage } from "./key-image.js";

export const ACTION_UUID = "dev.mtsu.accshift.switch";

/** How long a temporary title stays on the key. */
export const NOTICE_MS = 4000;

export class SwitchAccount {
  /**
   * @param {import("./accshift.js").Accshift} accshift
   * @param {{ language: () => string, setTimeout?: typeof setTimeout }} options
   */
  constructor(accshift, options) {
    this.accshift = accshift;
    this.language = options.language;
    this.setTimeout = options.setTimeout ?? setTimeout;
    this.keys = new Map();
  }

  forget(action) {
    const id = action.id ?? action;
    this.keys.get(id)?.reply?.close();
    this.keys.delete(id);
  }

  // SDK events for a key can have different action objects with the same id.
  begin(action) {
    this.forget(action);
    const id = action.id ?? action;
    const state = { current: () => this.keys.get(id) === state };
    this.keys.set(id, state);
    return state;
  }

  /** Title and image of a key from its settings. */
  async render(action, settings = {}) {
    const state = this.begin(action);
    await action.setTitle(settings.accountName ?? "");
    const image = settings.platform ? await keyImage(settings, this.accshift.io) : undefined;
    if (state.current()) await action.setImage(image);
  }

  async notice(action, state, title, key) {
    if (!state.current()) return;
    const notice = Symbol();
    state.notice = notice;
    await action.setTitle(translate(this.language(), key));
    this.setTimeout(() => {
      if (!state.current() || state.notice !== notice) return;
      state.notice = null;
      action.setTitle(title).catch(() => {});
    }, NOTICE_MS);
  }

  async keyDown(action, settings = {}) {
    const title = settings.accountName ?? "";
    const wasTemporary = this.keys.get(action.id ?? action)?.notice;
    const state = this.begin(action);
    try {
      if (wasTemporary) await action.setTitle(title);
      state.reply = await this.accshift.switchTo(settings);
      if (!state.current()) return;
      await this.notice(action, state, title, "key.sent");
      const result = await state.reply?.result;
      if (!state.current() || !result) return;
      if (result === "confirmed" && settings.platform === "steam") {
        state.notice = null;
        await action.setTitle(title);
        if (state.current()) await action.showOk();
      } else if (result === "unverified") {
        await this.notice(action, state, title, "key.unverified");
      } else if (["refused", "failed", "reconnect"].includes(result)) {
        await action.showAlert();
        await this.notice(action, state, title, `key.${result}`);
      }
    } catch (error) {
      if (!state.current()) return;
      await action.showAlert().catch(() => {});
      if (error instanceof CliError && error.code === "not_installed") {
        await this.notice(action, state, title, "key.notInstalled").catch(() => {});
      } else if (!(error instanceof CliError)) {
        this.accshift.log.error("key press failed");
      }
    } finally {
      state.reply?.close();
      state.reply = null;
    }
  }

  /**
   * A message of the property inspector; the answer goes through `send`.
   * `getPlatforms` answers `platforms`, `getAccounts` answers `accounts`,
   * a failure answers `error` with a translated message.
   */
  async message(payload, send) {
    const event = payload?.event;
    try {
      if (event === "getPlatforms") {
        await send({ event: "platforms", items: await this.accshift.platforms() });
      } else if (event === "getAccounts" && typeof payload.platform === "string") {
        const items = await this.accshift.accounts(payload.platform);
        await send({ event: "accounts", platform: payload.platform, items });
      }
    } catch (error) {
      const key = errorKey(error);
      if (key === "error.failed") {
        // A CliError's message comes from the CLI process: log its code only.
        const reason =
          error instanceof CliError
            ? `${error.code}, exit code ${error.exitCode ?? "none"}`
            : (error?.message ?? error);
        this.accshift.log.error(`accshift CLI ${event} failed: ${reason}`);
      }
      await send({
        event: "error",
        request: event,
        message: translate(this.language(), key, { message: error?.message ?? String(error) }),
      });
    }
  }
}

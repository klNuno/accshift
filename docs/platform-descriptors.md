# Platform descriptors

Most platforms in accshift are not code. They are a JSON file describing where
a launcher keeps its session, and one generic engine runs it. Adding a platform
therefore needs no compiler and no release: drop a file in a folder and the app
picks it up.

This document is the reference for that file. It covers the fields, how a
descriptor is validated, what it is allowed to touch, and how to try one out
without writing anything to disk.

## Where descriptors come from

There are two sources, and the app tells them apart on screen.

**Shipped.** `crates/accshift-core/src/platforms/descriptor/descriptors/*.json`
is embedded in the binary at build time. These are read-only: a file in the user
folder can never take over one of these ids. The frontend reads the very same
files to build its platform list, so a shipped descriptor describes a platform
once for both sides.

**User.** `<config root>/descriptors/*.json`, next to the custom themes. The
settings screen shows the exact folder, opens it, and reloads it on demand, so a
file added or edited there takes effect with no restart. A platform loaded this
way is labelled as user provided everywhere it appears.

Steam is neither: it stays hand-written Rust. VDF parsing, ban checks, the CS2
bridge and bulk editing are too specific to express as data.

## The shape of a file

```json
{
  "id": "acme",
  "schemaVersion": 1,
  "name": "Acme Launcher",
  "shortName": "Acme",
  "os": {
    "windows": { "...one profile per operating system..." }
  }
}
```

| Field           | Meaning                                                                                     |
| --------------- | ------------------------------------------------------------------------------------------- |
| `id`            | Stable key. Letters, digits, `-` and `_`, and it becomes the file name in the user folder.  |
| `schemaVersion` | `1` today. A descriptor written for another version is refused rather than half-understood. |
| `name`          | Shown in the interface.                                                                     |
| `shortName`     | Used inside messages, where the full name reads badly.                                      |
| `os`            | One profile per system: `windows`, `linux`, `macos`.                                        |

A platform may describe one system, or three, and be complete on some and absent
on others. That is not a broken descriptor: on a system it does not describe, the
platform simply does not appear.

## An OS profile

The shape, with every section empty. It is a map of what follows, not a file to
copy: an empty `identity.source` or `detect` is refused.

```json
{
  "roots": { "files": ["${LOCALAPPDATA}/Acme"], "registry": [] },
  "detect": { "executableResolves": true },
  "executable": { "fileName": "Acme.exe", "candidates": [] },
  "identity": { "source": {}, "format": {}, "current": "identity" },
  "state": { "files": [], "jsonMembers": [], "directories": [], "registryValues": [], "caches": [] },
  "close": { "processes": ["Acme.exe"] },
  "launch": {},
  "setup": {}
}
```

### `roots`: the sandbox

Every read and every write the engine performs must land inside one of these
roots. A path that resolves outside them is refused at run time, and a template
containing a `..` segment is refused at load time. `roots.registry` does the same
for registry keys, as `{ "root": "HKCU", "key": "Software\\Acme" }`, and
`roots.credentials` for the Windows Credential Manager, as the full names of the
generic entries the profile may read and write.

A root is written against a short list of placeholders: `${installDir}` plus the
well-known per-user and machine-wide directories of the OS the profile targets
(`APPDATA`, `Documents`, `LOCALAPPDATA`, `ProgramData`, `ProgramFiles`, `ProgramFiles(x86)`,
`PUBLIC`, `SystemDrive`, `USERPROFILE` on Windows; `HOME` and the `XDG_*` ones
elsewhere). Anything else is refused at load. At run time every declared root
must resolve on the machine: one that does not stops the operation with the root
named, rather than being dropped, because a sandbox with no roots left would
allow every path there is.

This is the field to get right first. It is the only thing standing between a
descriptor and the rest of the user's disk.

### `detect`: is the launcher here

`executableResolves` is true when the binary below can be found;
`pathExists` lists locations whose presence is enough. Any satisfied condition
means installed. A profile that declares neither is refused: a platform that can
never report itself installed is a mistake, not a choice.

### `executable`: finding the binary

`fileName` is appended when a candidate resolves to a directory. `candidates`
are tried in order, after the user's own path override (see `successor` for the one
exception):

| `kind`           | Fields                                                 |
| ---------------- | ------------------------------------------------------ |
| `path`           | `template`                                             |
| `registry`       | `root`, `key`, `value`                                 |
| `uninstallEntry` | `displayName`, `value` (defaults to `InstallLocation`) |
| `package`        | `family`, `applicationId`, `binary`                    |

`uninstallEntry` finds the launcher by the name it is listed under in the
installed apps, for this user first, then for the whole machine.

`package` is for an app from the Microsoft Store, or any other MSIX package:

```json
"executable": {
  "fileName": "Acme.exe",
  "candidates": [
    {
      "kind": "package",
      "family": "Acme.Launcher_0123456789abc",
      "applicationId": "App",
      "binary": "app/Acme.exe"
    }
  ]
}
```

`Get-AppxPackage *acme*` prints the `PackageFamilyName` for `family`. The
`AppxManifest.xml` of its `InstallLocation` has the other two, `Id` and `Executable`
of the right `<Application>`. The last part of `binary` is `fileName`.

Windows is asked where the package is each time, for the current user: its folder
changes with every update. A path the user picks inside that folder stands for the
package, not for the version of that day. The app is opened the way the Start menu
does it, so that it keeps its package, and takes no `launch.args`. `${installDir}` is
the folder of the binary, which nobody may write in: a packaged app keeps its session
elsewhere, often under `${LOCALAPPDATA}/Packages/<family>`.

`relativeProbes` covers launchers shipping per-architecture binaries
(`Binaries/Win64`), and `selectFilter` is the filter of the "choose the
executable" dialog, in the Windows `Name|pattern|Name|pattern` format with
`;` between patterns of one group (`Launchers|*.exe;*.bat|All files|*.*`).
Without it, a `windows` profile lists `.exe` files first and other profiles
open the dialog unfiltered, since Linux and macOS binaries have no extension.
Off Windows, a group accepting every file (`*` or `*.*`) also leaves the dialog
unfiltered.

### `identity`: what an account is

`source` says where the account id comes from:

| `kind`       | What it reads                                                                                                       |
| ------------ | ------------------------------------------------------------------------------------------------------------------- |
| `registry`   | `root`, `key`, `value`. The value is a text.                                                                        |
| `synthetic`  | Nothing: the launcher exposes no id, so one is minted at capture.                                                   |
| `logTail`    | `path`, `lineContains`, `prefix`, `nearWord`, `tailBytes`. Read most recent line first, with shared access.         |
| `jsonFile`   | `path`, `key`: member names joined by dots, `user.id`. The value is a text or a whole number.                       |
| `iniFile`    | `path`, `section`, `key`. Without `section`, the lines above the first one. Names match in any case.                |
| `nativeHook` | `name` picks a compiled hook, `paths` gives it the locations it may work on. Allowed only for `riot`, `discord`, `epic`, `ea`, `rockstar` and `claude`. |

`jsonFile` and `iniFile` read a UTF-8 file captured with the session: `path` is the
`live` location of one of the `state.files`, written the same way. For `jsonFile` it
may also be the `live` of a `state.jsonMembers` item whose `members` hold the first
name of `key`. A file that a switch leaves behind would keep naming the account that
left, and the next capture would go under it. Give that item `clearOnSetup`, so that
an add never takes the account that was there for the new one:

```json
"identity": {
  "source": {
    "kind": "jsonFile",
    "path": "${LOCALAPPDATA}/Acme/session.json",
    "key": "user.id"
  },
  "format": { "charset": "digits", "maxLength": 20 },
  "current": "identity"
}
```

A value that does not fit `format` names nobody.

`format` is `charset` (`digits`, `hex`, `alphanumeric`, `uuid`), `maxLength`,
`minLength`, `lowercase` and an optional `invalidMessage`. Account ids are joined
into snapshot paths, so the charset is a path-traversal guard first and a sanity
check second.

`name`, optional, lists where the launcher keeps a name to show for the account, a
user name or an email address. The first one that answers wins:

| `kind`       | What it reads                                                                                                        |
| ------------ | -------------------------------------------------------------------------------------------------------------------- |
| `jsonFile`   | `path`, the `live` location of one of the `state.files`, and `key`. When the value is a signed token (a JWT), `claim` says which of its claims is the name. |
| `credential` | `target`, one of the `state.credentials`, whose entry holds JSON, and `key`.                                         |
| `nativeHook` | `name` and `paths`, for the same platforms as in `source`. It is asked about one account by its id.                  |

```json
"name": [
  { "kind": "jsonFile", "path": "${LOCALAPPDATA}/Acme/session.json", "key": "tokens.id", "claim": "email" }
]
```

`jsonFile` and `credential` are read in the account's own capture, or in the live
session for the account that is signed in. A hook is only asked about that one: the
name it gives is stored with the capture. A name is only shown: one the user typed
always wins, two accounts may have the same one, and no account is ever told from
another by it. Once captured it is kept in plain config: `key` must name something to
show, never a token or a password.

`current` is `identity` (read live every time) or `config` (remembered by us,
for launchers that keep no readable marker). `discovery` widens the account list
with places accounts leave a trace, so accounts added outside accshift still show
up.

With `config` and any source but `synthetic`, accshift can tell that the user
signed in to another account from the launcher. That session is captured under its
own id, and listed, before a switch or an add replaces it. An account the user
forgot is remembered as such and is not captured again until they add it back.

With `synthetic`, nothing says whose session is live, and a session signed in from
the launcher is captured under the account accshift last put in place. The capture
it replaces is therefore kept, once, inside the account's snapshot, and the account's
menu offers to bring it back. A session is what the items flagged `snapshotMarker`
hold, only those also flagged `clearOnSetup` when there are some. When it is
unchanged nothing new is kept, and neither a signed-out capture nor what a sign-out
leaves behind takes the place of the session already kept. A restore first captures
the live session over the account's latest capture: asked right after a sign-in from
the launcher, with no switch in between, it brings back the older of the two captures
and drops the newer.
Set `beforeCapture` too, so a switch refused because the launcher stays open
captures nothing.

When accshift put no account in place, an add takes the session it finds as the
account being added, whatever `adoptSignedIn` says, unless the listed accounts already
have copies of all that `clearOnSetup` would delete. A switch lists such a session too,
under an id of its own, before it replaces it, even one that `clearOnSetup` leaves
alone. A forgotten account that is still signed in is listed again this way. After a
restore cut halfway, what is live may be half a session: both stop, as below, until the
user signs out.

A hook may read an id that the launcher writes beside the session, once it has started
on the account, as `ea-user-files` does. A switch or an add then remembers the account
it put in place. That account stays the answer while the session is the very same file.
Once the launcher has replaced it, only an id written after the switch counts, and until
there is one nobody is named. Nor is anybody when the session is clearly newer than the
id beside it: the launcher renewed it, or somebody else signed in since, and its next
start tells which.

Such a launcher may also trade its session for another each time it starts. Closed
halfway, it leaves one that nothing opens any more. So before it is closed it gets time
to write the next one, then the id: up to 30 seconds from its start, or from the last
session it wrote.

`jsonFile`, `iniFile` and every other `nativeHook` read the id in the session itself. With
`current` set to `identity`, when `captureWhen` finds a session that does not say
whose it is, a switch or an add stops there and asks the user to sign out, or to
sign back in when that is already done, rather than replace it with no copy kept.
Where a sign-out in the launcher ends the copies too, the hook says so, as
`rockstar-auto-sign-in` does, and the user is asked to sign in again instead. With an
id written after the session, as for `ea-user-files`, the launcher is started again and
the user is asked to wait until it has opened.
With `jsonFile` and `iniFile` both also stop there without `captureWhen`, whatever
`current` says, and when the file holds an id whose session could not be captured: the
account has no copy, or the markers hold something that no copy has.
Nothing says then whether a sign-out ends the copies, so the user is asked to sign in
if the launcher wants it, and not to sign out.

With those two, when `captureWhen` finds no session, an add clears nothing, whether the
file names somebody or not: the launcher opens on its sign-in screen by itself, or on a
session kept somewhere the descriptor does not look.

### `state`: what is captured and restored

`files`, `directories`, `jsonMembers` and `registryValues` each pair a `live` location
with a `snapshot` name inside the account's encrypted snapshot directory. `credentials`
does the same for a whole entry of the Windows Credential Manager, named by its
`target`: `{ "target": "acme.session", "snapshot": "credential.json" }`. A
registry value may be of any type, and comes back with the same type and the same
bytes, except that a plain text (`REG_SZ`) loses the blanks around it. One that holds
nothing counts as missing. The flags that matter:

- `snapshotMarker`: an account can be switched to only when at least one of its
  markers holds something. An empty file or folder does not count. With `current` set
  to `identity` and an id read in the session itself or by a hook, the account that is
  signed in needs no capture: the switch takes it.
- `clearOnSetup`: deleted when a setup flow clears the live session. When one of
  the items cannot be, the others are put back and nothing is added.
- `removeLiveBeforeRestore`: for hidden or system files, which cannot be
  truncated in place on Windows.
- `clearSnapshotWhenSourceMissing` (default true), on every kind of item: drops a stale snapshot when the live source is gone at
  capture time, so a later restore cannot resurrect another account's session.
  Set it to false where a missing source means the launcher has not written it
  back yet rather than the account signing out, or the capture throws away the
  only copy the user has.

A capture replaces the account's whole snapshot or nothing: when one item cannot
be read, the earlier snapshot stays as it was. A restore, or the clearing before an
add, is undone when one of its steps fails, and at the next start or the next
operation when accshift itself was stopped halfway. When the undo fails too, the
launcher is left closed and the next operation tries again. If the launcher wrote any
item of the state in between, nothing is undone: the live session stays as it is, no
account is shown as signed in, and no snapshot already stored is replaced by it.

`caches`, files or folders, are wiped after the incoming session is in place and never captured, and
`captureWhen` guards the capture itself: a session the user signed out of by hand
would otherwise overwrite a good snapshot with an empty one.

`writeAccess` names one folder below `${installDir}/`, for a game installed where a
user only reads, as under `Program Files`. Windows only, and only in the descriptors
that ship with accshift: a file of yours that has it is refused, since no file may get
your user new rights on a folder. Before a switch, an add or a return to the
previous session changes anything, and once the launcher is closed (`close.beforeCapture`
is required), accshift tries for real to create, rename and delete something there. When
it cannot, Windows asks the user to let its own `icacls.exe` run as administrator, once:

```
icacls.exe "<folder>" /grant "*<SID of the current user>:(OI)(CI)M" /L /Q
```

That gives the user who runs accshift, and nobody else, the right to change what is in
that folder, now and later. The rest of the game stays read only. Then accshift tries
again. When the user refuses, nothing was changed and the error says what to accept.
The right is never asked for a read or a capture, never through a link, whether the
folder is one or anything above it up to the game's own folder, and not for a folder
that is not there: the user is then asked to start the game once. To take the right
back, in a terminal run as administrator:

```
icacls "<folder>" /remove:g "<your Windows user name>"
```

It takes back every right given to that user by name on that folder, so also one that was
there before. What the folder inherits stays.

A `live` value is normally a string. An array means the same thing lives in one
of several places depending on how the launcher was installed: the first that
exists wins, and the first listed is used when none do.

#### `jsonMembers`: a session inside a settings file

Some launchers keep the session in the file that also holds the language, the window
and the rest. Captured whole by `files`, that file would take every setting back in
time at each switch. `jsonMembers` captures the members you name and nothing else:

```json
"jsonMembers": [
  {
    "live": "${APPDATA}/Acme/config.json",
    "snapshot": "tokens.json",
    "members": ["oauth:tokenCache*"],
    "snapshotMarker": true,
    "clearOnSetup": true
  },
  {
    "live": "${APPDATA}/Acme/config.json",
    "snapshot": "last-account.json",
    "members": ["lastAccountId"],
    "clearOnSetup": true
  }
]
```

- `members` are names at the top level of the file. A name is taken whole: `a.b` and
  `a:b` are each one member, not a path. To hold something deeper, name the member
  that contains it. A name that ends with `*` is every member that starts with the rest,
  for a launcher that adds a version to it.
- A restore writes the captured members into the live file, removes the named ones the
  account does not have, and leaves every other byte as it is. When the live file does
  not exist, it is made of the captured members alone.
- `clearOnSetup` removes the named members and keeps the file.
- As a `snapshotMarker`, an item whose members are all `null`, `""`, `[]` or `{}` does not
  count as a session. Put what proves the session in one item, and what only goes with it
  in another, as above: the two may share a file.
- `clearSnapshotWhenSourceMissing` applies when the file holds none of the members.
- A live file that is not a JSON object in UTF-8 stops a capture, a switch or an add
  before any part of the session changes.
- A file is either in `files` or in `jsonMembers`, and a member of it in one item only.
- Two items of the same file write its `live` with exactly the same text.
- The file is outside the folders of `directories` and `caches`, which are replaced or
  emptied whole. When two paths of the state turn out to lead to one place on a PC, the
  operation stops before any part of the session changes.

### `close` and `launch`

`close.processes` are shut down before any file is touched, with `timeoutMs` for
all of them and `settleMs` afterwards so exit-time flushes land. List the launcher
itself first. When one of them stays open, the operation stops there and changes
nothing. Only the current user's session counts: another user's launcher and the
Windows services are left alone. `beforeCapture` moves the shutdown ahead of the capture, for clients that only write their
session out when they exit.

A name may not be enough: a command-line tool can be called like the launcher, in
any case. `insideInstallDir` lists those of `processes` that other programs are named
like. For these names, only the processes that run from the folder of the launcher's
binary, or from one below it, count as the launcher. When the binary is a link, that
is the folder of the file it points to. On macOS, that is the whole `.app` around the
binary. For a `package`, that is the whole package, in any version. Linux does not
take this list: an AppImage or a start script runs the launcher from another folder.
The others are neither waited for nor closed. When the launcher is not found, nobody
can tell: a process of that name then stops the operation, and stays open. The names
that are not in the list are closed wherever they run from, like a helper that several
launchers of a publisher share.

`launch.args` are passed to the binary, optionally only when the resolved binary
is named `argsOnlyFor`, which is how a launcher reached through an updater stub
gets its hand-off argument without confusing the real client. A binary that asks for
administrator rights makes Windows ask the user at each start, as a double click on it
does, whoever wrote the descriptor.

### `setup`: adding an account by signing in

`trigger` is polled while the user signs in; once every condition holds the
launcher is closed so it flushes, and `confirm` is re-checked before anything is
captured. `captureWhen` takes the same conditions:

| `kind`              | Holds when                                                                                        |
| ------------------- | ------------------------------------------------------------------------------------------------- |
| `newIdentity`       | The user signed in to an account that has nothing captured yet.                                   |
| `identityPresent`   | The identity source gives an id.                                                                  |
| `pathNonEmpty`      | `path` has content. `recursive` also looks in the folders below. `minBytes` is the least a file must weigh to count. |
| `pathFresh`         | `path` has content written in the last `windowMs`.                                                |
| `jsonValue`         | The JSON file at `path` holds something at `key`, names joined by dots, `*` last: `a.tokens*`.    |
| `credentialPresent` | The Credential Manager holds `target`, or cannot say.                                             |
| `anyOf`             | One of `conditions` does.                                                                         |
| `sinceStart`        | `ms` have passed since the add started.                                                           |

`settleMs` leaves the launcher open that long once `trigger` holds. A launcher made with
a web browser writes its cookies up to 30 seconds late, and closing it sooner loses them.
There is no wait when the user closes it first. When `confirm` then fails, the launcher
opens again and the wait starts over.

`adoptSignedIn` takes the session already on the machine as the new account,
instead of wiping it and asking the user to sign in again. With `synthetic`, an add
does it without being asked.

When `clearOnSetup` deletes what the id is read from, or a hook reads it, an add also
ends on an account that is already listed: a browser often signs in to the last one by
itself. The session is captured again under that account, and the user is told that
nothing was added.

### `successor`: a launcher that was replaced

Some makers replace their launcher with one that keeps its session elsewhere, and
move users over a few at a time. `successor` holds a second profile, whole, for the
new one. It is used instead of the outer profile as soon as its own `executable` is
found, whether or not the old binary is still there.

Both share the accounts, so `identity.format` must be the same. A capture works only
in the launcher it was made in: `snapshot` names must differ, an account that has
only an old capture is asked to sign in once, and each capture is kept in case the
user goes back. A `successor` cannot have one of its own.

The user's path override may date from the old launcher, whose binary can still be
there. For the new one it counts only when it leads to a place its `executable` lists.

A launcher that updates itself is gone for a moment, and the other one then looks
installed. An operation that sees the launcher change stops before it replaces the
live session.

## Path templates

Locations are written with `${...}` placeholders. `${installDir}` is the
directory holding the launcher binary. `${Documents}` is the documents folder of the
user on Windows, wherever they or OneDrive moved it: Windows is asked for it, and an
environment variable of that name is ignored. Every other name is an environment
variable. Both separators are accepted and normalised for the running system, so
one template serves Windows and Linux where the layout allows it.

```
${LOCALAPPDATA}/Acme/session.json
${installDir}/config/user.cfg
```

A template with an unclosed `${`, an empty or oddly spelled placeholder name, or
a `..` segment is refused at load time. So is, in a Windows profile, a segment
ending with a dot or a space, or holding a `:` after the drive letter: Windows
reads those as another name.

## Validation

A descriptor either loads or is refused with the file, the offending field and
what was expected:

```
Invalid platform descriptor acme.json: field `schemaVersion` expected 1, found 99
Invalid platform descriptor acme.json: field `os.windows.state.files[0].live`
  expected a path that stays inside its roots, found a `..` segment
```

A file that is not valid JSON, or that names a variant or a field the schema does
not have, is located by line and column instead of by field path, since there is
no descriptor to point into yet:

```
Invalid platform descriptor acme.json: field `line 14 column 27` could not be
  read: unknown variant `file`, expected one of `registry`, `synthetic`,
  `logTail`, `jsonFile`, `iniFile`, `nativeHook`
```

There is no silent failure at run time: a field the engine does not understand is
a rejection, not something discovered halfway through a switch. Unknown fields
are refused too, so a typo in a name reads as an error rather than as a setting
that quietly does nothing.

Refusals are not swallowed. The settings screen lists every file the folder holds
that did not load, with the message above, next to the ones that did.

## Trying one without installing it

Two ways to see what a descriptor would do before it does it.

**In the app.** "Add from a file" reads the file, validates it and shows the
sandbox roots and every file, registry value, credential and process a switch would
read, copy, write or close, for the launcher and its `successor`. Nothing is
written until the file is actually added, and only what the preview showed is: a
file that changed in between has to be previewed again. A descriptor whose id is
already shipped says so instead of offering a button.

**From the CLI**, for a platform that is already installed:

```
accshift dry-run <platform> <account-id>
```

Both print the same plan, built by the same code that performs the switch. The
plan never claims to have run.

`accshift descriptors` is the other half: it lists what the folder loaded and
every file it refused, with the field that caused it. That is the fastest loop
while writing one.

## Adding a platform

1. Copy the closest shipped descriptor from
   `crates/accshift-core/src/platforms/descriptor/descriptors/`. `jagex.json` is
   the smallest complete one.
2. Put it in the descriptor folder the settings screen shows, or add it from a
   file, and read the plan.
3. Iterate: edit, reload, read the refusal, fix the named field.
4. To propose it for the app itself, open a Platform request issue as described
   in [CONTRIBUTING](../.github/CONTRIBUTING.md) and attach the descriptor. A
   platform is hard to review without someone who owns an account on it.

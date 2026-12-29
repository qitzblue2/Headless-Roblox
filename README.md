# RCC: Roblox Console Client

A lightweight terminal client for Roblox, in the spirit of Minecraft Console Client. No Roblox
Player, no rendering, no GPU.

## What it can and cannot do

**RCC cannot join arbitrary experiences as a player.** Roblox game servers start replication only
after the client answers an anti-cheat challenge, and answering it from another program would be
an anti-cheat bypass. Roblox also prohibits alternative clients by name.
[docs/FEASIBILITY.md](docs/FEASIBILITY.md) has the research and sources.

**Before distributing RCC**, read the section "What the announcement means for RCC itself" there:
the search and server list commands may count as replicating Roblox's catalog discovery.

| | Any experience | Experiences you control |
|---|---|---|
| Search, details, public server list | Yes | Yes |
| Live session with a running server | No | Yes |
| Player list, positions, health, joins and leaves | No | Yes |
| Your character | No | An **NPC**: spawn, walk, jump, position, health |
| Send messages | No | Yes, filtered, shown as system messages |
| Game-specific commands (`/do`) | No | Yes |
| Read player chat, list friends, join as a real player | No | No |

Live sessions use Roblox's documented Open Cloud APIs and a small companion script in your game:

```
RCC  -- publishMessage -->  MessagingService  -->  companion script in your server
RCC  <-- read item ------  MemoryStore       <--  companion script in your server
```

RCC shows CONNECTED only after the game server has acknowledged the session, and reports an action
as done only after the server has answered.

## Build

Needs Rust 1.95 or newer and a C compiler (on Debian/Ubuntu: `build-essential` and `cmake`).

```bash
cargo build --release
```

```bash
./target/release/rcc
```

Discovery works immediately:

```
/search build an ai
/servers 125668991074299 free=1
/more
```

## Connect to your own experience

1. **Add the scripts** in Studio:
   - `companion/RccCompanion.server.luau` as a Script in ServerScriptService
   - `companion/RccMessages.client.luau` as a LocalScript in StarterPlayerScripts
   - optionally `companion/RccActions.example.luau` as a ModuleScript named `RccActions`, next to
     RccCompanion, for `/do`
2. **Put your user ID** in `OperatorUserIds` in RccCompanion. Roblox requires text from outside to be
   filtered, and its filter needs the author to be online, so `/chat` and `/whisper` work only while
   an operator is in that server.
3. **Publish**, and start a live server (Studio play tests have no server ID and do not count).
4. **Create an API key** at https://create.roblox.com/dashboard/credentials, limited to your
   experience, with only these scopes:
   - `universe-messaging-service:publish`
   - `memory-store.sorted-map:read`
5. In RCC:

```
/apikey
/connect <place_id>
/spawn
/move 10 5 -20
```

## Commands

`/help` lists everything, with aliases. Tab completes commands, accounts, server IDs, players and actions.

| Group | Commands |
|---|---|
| Discover | `/search` `/place` `/servers` `/more` |
| Connection | `/connect` `/server` `/leave` `/reconnect` `/status` |
| In a server | `/players` `/position` `/spawn` `/despawn` `/move` `/jump` `/chat` `/whisper` `/actions` `/do` |
| Accounts | `/accounts` `/switch` `/sessions` `/apikey` `/login` `/whoami` `/logout` |
| System | `/performance` `/config` `/help` `/quit` |

## Accounts and security

- Each account has its own credentials and at most one session. There is no cookie store.
- Credentials are kept in one encrypted file (Argon2id, XChaCha20-Poly1305), locked by a passphrase:
  `~/.local/share/rcc/vault.json`, or `%APPDATA%\rcc\vault.json` on Windows.
- RCC never asks for a Roblox password or a `.ROBLOSECURITY` cookie. Do not give it one.
- `/login` is optional. It only confirms which Roblox account you are, using Roblox OAuth. Register an
  app at the credentials page with the scopes `openid` and `profile` and the redirect URL
  `http://localhost:8765/callback`, then set `oauth.client_id`. On a VPS, forward the port first:

```bash
ssh -L 8765:localhost:8765 user@your-vps
```

## Running unattended

Set `auto_connect: <place_id>` for the accounts, put the passphrase in a file only the service user
can read, and run:

```bash
RCC_PASSPHRASE_FILE=/etc/rcc/passphrase ./target/release/rcc --service --config /etc/rcc/config.yaml
```

SIGTERM ends all sessions cleanly, so this works directly as a systemd `ExecStart`.

## Extending

Game-specific behaviour lives in the experience, not in RCC. Each function in the `RccActions` module
becomes a `/do` command, and RCC discovers them when it connects.

## Measured resource use

Release build, Linux x86-64, service mode, 50 players in the server, over 35 seconds:

| Sessions | Memory (RSS) | CPU (one core) | Requests | Response data |
|---|---|---|---|---|
| 1 | 6.3 MB | 0.03% | 0.4/s | 1.1 KB/s |
| 10 | 6.5 MB | 0.20% | 3.7/s | 12 KB/s |

Measured against a local mock over plain HTTP, so real TLS connections will use somewhat more.
Unlocking the vault briefly takes about 25 MB. With real HTTPS lookups a debug build used 16 MB.

## Test status

| Area | How it was tested |
|---|---|
| Search, details, server list, paging | Against live Roblox services |
| Sessions, reconnection, isolation, OAuth, errors | Automated tests against local mock servers |
| Companion script | Real script and real RCC binary together, with the Roblox engine mocked (`tests/e2e`) |
| **Live session in a published experience** | **Not yet tested.** Needs an experience and API key |
| **OAuth against Roblox** | **Not yet tested.** Needs a registered app |

```bash
cargo test
```

```bash
lune run tests/e2e/run.luau target/debug/rcc
```

The second needs [Lune](https://github.com/lune-org/lune).

## Known limits

- A command takes about one to three seconds, because state is polled.
- With no player online there is no server to connect to.
- Player lists stop at 150 names.
- `max_memory_mb` blocks new sessions. It does not end running ones.
- The server list and search endpoints are not in Roblox's current public reference and may change.

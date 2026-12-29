# Stage 1: Roblox networking research and feasibility

Researched 2026-12-29. Every claim carries one of these labels:

- **Official**: Roblox documentation or Terms.
- **Observed**: requests made during this research.
- **Third-party**: reverse-engineering write-ups. Not reproduced here, so treat as unverified.

## Conclusion

| Question | Answer |
|---|---|
| Can an independent program speak to Roblox game servers? | Third parties report yes. |
| Can it do so without defeating a security control? | **No.** Replication starts only after the client answers an anti-cheat challenge. |
| Does RCC join as a player? | **No, and it will not claim to.** |
| Is there a permitted way to have a live session with a running server? | **Yes, for experiences you control**, through Open Cloud. RCC implements this. |

## Public experiences: follow-up research

Question: can RCC join experiences the user does not own, without exploits, as a normal player would?

Ownership is not a rule RCC adds. Joining a *public* experience as a player needs the native
join, and every route to it was checked:

| Route | Result |
|---|---|
| Open Cloud or OAuth | No join operation in the published reference or scope list. OAuth proves who you are; it does not give a game connection. |
| Join service without a session | Observed: one anonymous request to `gamejoin.roblox.com/v1/join-game` returned "Unable to join Game 211" and no ticket. |
| Independent native client | Stopped by the `0x9B` anti-cheat challenge (section 1), however the client is written and whatever it is used for. |
| Permission from Roblox | **Explicitly refused.** Staff announcement, 11 Dec 2026 [11]: "A specific callout on alternative clients: Do not build them. They violate our Terms, and Roblox will actively seek to block their distribution." |
| Official client, started through a deep link | Permitted and documented [12], including `gameInstanceId` for one server. It runs the graphical client, so it does not meet the headless requirement. |

So the limit is not only missing documentation. An independent client for public experiences is
prohibited by name, and cannot work without an anti-cheat bypass. The architecture is therefore
unchanged: live sessions use Open Cloud, which the same announcement lists as permitted, and
Open Cloud sessions need the experience owner's API key and companion script. An owner who is not
you can also set this up and issue you a key.

### What the announcement means for RCC itself

It defines an alternative client as one that "replicates or replaces one or more core features of
the Roblox app experience (e.g., Roblox catalog discovery)", and also prohibits automating gameplay.

- The Open Cloud session features are on the permitted side.
- **`/search`, `/place` and `/servers` are at risk**, because they resemble catalog discovery.
- The name "Roblox Console Client" and the description "client for Roblox" invite the same reading.

These should be reconsidered before RCC is distributed.

## 1. The native join path

| Step | What is known | Source |
|---|---|---|
| Join ticket | `gamejoin.roblox.com` returns a join script with endpoints, tickets and transport settings. It needs a signed-in web session and has no public documentation. | Third-party [1] |
| Transport | RakNet is being replaced by "RbxTransport", built on QUIC (ngtcp2), HTTP/3 (nghttp3) and TLS 1.3 raw public keys. | Third-party [1][2] |
| ALPN | `rbx-rtcio` is reported for the current raw QUIC binding; older notes say `RbxTransport` or `h3`. The WebTransport path reportedly stopped being accepted around 19 Dec 2026. | Third-party [1][3] |
| Routing | UDP packets carry a proprietary "RUPP" prefix. Packets without it are reportedly dropped silently. | Third-party [1][2] |
| Client fingerprint | Handshakes that differ from the official client's cipher list, extension order or transport parameters are reportedly dropped. | Third-party [3] |
| Client identity | Join messages carry a build hash, a platform name, script hashes and an obfuscated hash of the ticket. | Third-party [1] |
| **Anti-cheat gate** | The server sends message `0x9B`, containing bytecode, and expects the correct result within about 16 ms. A wrong answer ends the session. Peer ID and replication come only after a correct one. | Third-party [1] |
| Older RakNet path | AES-256-GCM envelope. The key derivation and a per-packet **anti-tamper token** live inside the client binary. | Third-party [4] |

### What is missing, exactly

A native join would need all of these:

1. An impersonated official-client TLS/QUIC fingerprint.
2. Forged build, platform and script-integrity values.
3. **A forged answer to the `0x9B` anti-cheat challenge** (QUIC), or a forged per-packet anti-tamper token (RakNet).
4. Decoders for schema, instance replication, physics and events. This part is ordinary engineering.

Items 1 to 3 exist to establish that the peer is the genuine client. Supplying them from
another program is an anti-cheat bypass, however it is implemented. The project brief excludes
that, and so do the Roblox Terms of Use [5], under which users may not:

> (b) copy, modify, distribute, publicly perform or display, **reverse engineer** [...] the Services
> (c) **circumvent any technological measure** designed to protect the Services

The API section also requires clients to "only access an API by the means described in the
documentation of that API, and refrain from misrepresenting or masking your identity or your
API Client's identity".

A partial QUIC implementation was considered and rejected. A generic handshake cannot reach a
game server without items 1 and 2, so it would only have looked like progress.

### Royer and similar projects

- **Royer** [6] advertises walking and chat over RakNet, while its own issue tracker says its session
  establishment still needs validating against real traffic. It also suggests pasting
  `.ROBLOSECURITY` into a `.env` file. Neither approach is used here.
- **custom-client-1** [1] is the most complete public account, and shows why item 3 cannot be avoided.
- **Roblox-RakNet-Decompilation-Project** [4] is a passive decoder that documents the same wall on the
  RakNet side.

No code, constants or packet formats from these projects are used in RCC.

## 2. What is possible

### Live sessions, through Open Cloud

| Direction | API | Status |
|---|---|---|
| RCC to server | `POST /cloud/v2/universes/{id}:publishMessage`, delivered to `MessagingService` | Official [7] |
| Server to RCC | `GET /cloud/v2/universes/{id}/memory-store/sorted-maps/{map}/items[/{id}]` | Official [8] |

A small script inside the experience publishes real server state and carries out commands. RCC
reports CONNECTED only after that server has acknowledged the session.

Consequences:

- It works only where you can add the script and create an API key.
- RCC appears as an **NPC run by your server**, not as a player. It does not take a player slot.
- MemoryStore Open Cloud accepts API keys only, so OAuth cannot carry a session.
- Messages are limited to 1 KiB and state items to 32 KB.
- Nothing needs an inbound port on the VPS.

### Discovery

| Function | Endpoint | Status |
|---|---|---|
| Experience details | `games.roblox.com/v1/games?universeIds=` | Official (legacy reference) |
| Place to universe | `apis.roblox.com/universes/v1/places/{id}/universe` | Observed, not in the current reference |
| Public servers | `games.roblox.com/v1/games/{place}/servers/Public` | Observed, not in the current reference |
| Search | `apis.roblox.com/search-api/omni-search` | Observed, not in the current reference |

The last three answer without sign-in but are not in the current public reference, so
they can change without notice, and the API terms quoted above favour documented endpoints. RCC
uses them read-only, one request per command, identifies itself honestly and obeys `Retry-After`.

### Authentication

| Method | Used for | Status |
|---|---|---|
| OAuth 2.0 with PKCE | Confirming which Roblox account you are | Official [9] |
| Open Cloud API key | Live sessions | Official [10] |
| Username and password, or `.ROBLOSECURITY` | Not implemented | Would only serve the native join. A cookie grants full account control. |

MFA and CAPTCHA happen on Roblox's own page in your browser. RCC never sees them.

## 3. Unsupported, and why

| Feature | Reason |
|---|---|
| Joining an experience you do not control | Anti-cheat gate, above |
| Joining as a player | Same |
| Listing friends | The endpoint refuses requests without a web session (observed: HTTP 403) |
| Reading player chat | Possible for a game script, but it would export chat, including children's, off the platform. Deliberately left out. |

## Sources

1. https://github.com/pal3241/custom-client-1 (README and FINDINGS)
2. https://github.com/shade317/rbx-transport
3. https://github.com/alexkkork/rove (pull requests 25, 30, 31; read through search summaries only)
4. https://github.com/topologyorgboi/Roblox-RakNet-Decompilation-Project
5. Roblox Terms of Use, as filed with the New York Attorney General for Q1-Q2 2026:
   https://ag.ny.gov/sites/default/files/social-media-policy-report/2026-q1q2-roblox-corporation-policy-1.pdf
6. https://github.com/pal3241/Royer and its issue 1
7. https://create.roblox.com/docs/cloud/guides/usage-messaging
8. https://create.roblox.com/docs/cloud/guides/memory-stores/sorted-map
9. https://create.roblox.com/docs/cloud/auth/oauth2-overview
10. https://create.roblox.com/docs/cloud/auth/api-keys
11. https://devforum.roblox.com/t/a-reminder-about-third-party-apps-launchers-and-extensions/5027773
12. https://create.roblox.com/docs/production/promotion/deeplinks

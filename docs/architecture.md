# SSH Remote: what it does, and how it is built

One app reaches other computers (by SSH or by a remote access ID) as terminals, screens and
files, and lets other people reach this one. Everything a user needs for that is built in;
extensions only add looks, commands and panels.

## What it does

| Group | Features |
|---|---|
| Going out | SSH host (alias, `user@host[:port]`, IP) as terminal, screen or files; a computer by its ID and password as screen or files; this computer's own terminal, screen and files |
| Coming in | Remote access by ID: on and off, password, two-step code, relay, start with the computer (Windows service); asking the person here first, and the rights viewers have (changed live in the window shown here); found on this network and reached straight; moved past the relay onto a straight path through both routers (`udp`, NAT hole punching); who is connected now, and ending it; the addresses others reach this computer at (ID, IP, host name) |
| Computers | One list: favorites, recent, `~/.ssh/config` aliases, computers by ID, this computer; per computer its user, port, key, saved password and tunnels |
| Tunnels | Local, remote and SOCKS port forwards through an SSH computer or a computer reached by its ID, started by hand or with the app |
| Workspace | Tabs and split panes, each pane a terminal, screen or files on one connection, or a web app; full screen; reconnecting; chat, voice calls, sound, clipboard with files, recording, sharing one window or program; the computer itself (lock, restart, its input kept out, its screen hidden); files and screenshots dropped or pasted on a terminal copied to where its shell runs |
| Web apps | A site (`https://…`, or a tool an extension lists) as a pane: a page of Chrome, Edge or Chromium run with no window (`capture::browser`), with back, forward and reload |
| Settings | Appearance, SSH keys, saved passwords, backup, extensions, parts of the app on or off, about |
| Servers and command line | Web gateway (`sshremote web`), MCP server (`sshremote mcp`), terminal viewer (`sshremote HOST`), `remote-access`, `ext`, `module` |

## Roles

Each part has one job, and new features go to the part whose job they are:

| Part | Its job | Where |
|---|---|---|
| The window | Tabs, split panes, full screen, the home and Quick open, Settings | `gui/workspace`, `gui/home`, `gui/settings` |
| A pane | Shows one thing: a terminal (`termwin`), a screen (`gui/remote`) or files (`filewin`) of one connection; a screen's toolbar fits what it shows (a computer's, or a page's: back, forward, reload) | `gui/remote`, `termwin`, `filewin` |
| A screen's source | Pictures out, input in, through the `capture::Capture` trait: this computer (GNOME, Windows), a test desktop, a web page (`browser:URL`, which also takes the pane's size) | `capture` |
| The agent | Serves one viewer from one source: frames, input, files, terminals, clipboard, sound, chat | `agent`, `files`, `clip`, `audio` |
| Connections | Reaching the agent: a local child, `ssh`, or the relay by ID (sealed, maybe moved onto a straight path) | `transport`, `net`, `udp`, `relay` |
| Coming in | Remote access by ID: the service, its settings, who is connected, the icon | `access`, `service`, `gui/tray` |
| Computers | One list of what can be opened: SSH hosts, IDs, web apps, with names, tags and passwords | `computers`, `vault` |
| Extensions | Add-ons declared in a manifest: looks (layers), scripts (WASM commands), resident programs, and tools in a pane (web apps) | `ext`, `exthost`, `script` |

A web app is a screen like any other: its source is a page instead of a desktop, so the pane, the
agent and the picture's path are the same; extensions add tools by naming addresses, not code.

## One app

There is one edition. The remote desktop, the web gateway and the MCP server are part of it, so no
extension provides them and no second program has to be fetched for them. A part a user does not
want is turned off in Settings > Parts (`sshremote module off ID`).

Extensions are add-ons only: style packs (background layers), WASM scripts and commands (text
tools), resident extensions (status bar, panels, palette commands, forms), and tools that open in a
pane (web apps). They run as their own
processes or in a WASM sandbox and may do only what their manifest's permissions name.

Port forwarding is SSH's own and is built in, per computer.

## The code

| Layer | Modules | |
|---|---|---|
| Engine | `proto`, `net`, `udp`, `transport`, `session`, `agent`, `capture/*`, `video`, `audio`, `files`, `clip`, `chat`, `pty`, `conpty`, `keys`, `xk`, `keygrab`, `access`, `relay`, `service`, `admin`, `console_user` | kept |
| Login screen (Linux) | `capture/kms` (the screen from DRM/KMS, EGL for tiled buffers, uinput for input), `console` (logind: login screen, locked, open), `loginscreen` (root's service and its copy) | new |
| Languages | `lang` (`t!`/`n!`, the tables in `assets/lang/*.json`, deflated by `build.rs`), `vendor/epaint` (egui's text layout with right-to-left runs in reading order) | new |
| Coming in | `grant` (rights), `hostctl` (the computer itself), `porttunnel` (tunnels by ID), `lan` (found nearby, Wake-on-LAN), `totp` (two-step codes), `record` (MP4) | new |
| Data | `computers` (the one list), `tunnels`, `vault`, `hosts` (settings and `~/.ssh/config`), `backup` | `computers` and `tunnels` new |
| Servers | `web`, `mcp` | kept |
| Window | `gui/mod.rs` (app, windows), `gui/home/*` (this computer, connect, computer sheet, quick open), `gui/settings/*`, `gui/workspace/*`, `gui/remote/*`, `termwin/*`, `filewin` | home and settings new |
| Extensions | `ext` (manifests, registry, install), `exthost` (resident), `script` (WASM) | without providers |

## The home window

Two columns, each fact shown once.

**Left: this computer, as others reach it.** Its name; its addresses, each with a copy button: the
remote access ID, its IP addresses, its host name, and `user@IP` when an SSH server answers here;
the remote access switch and password (show, copy, new); who is connected, each with Disconnect;
remote access settings (relay, start with the computer) in a sheet of their own.

**Right: going out.** One address field takes anything: an alias, `user@host[:port]`, an IP, or a
nine-digit ID. Under it, what was recognised ("SSH host", "Computer by ID", "This computer") and
the actions it allows: Terminal, Screen, Files (an ID has no terminal). A password field appears in
the same card only when the address needs one: an ID, or an SSH computer that refused the keys (or
when asked for with the key button). There are no fields inside drop-downs.

Below, the computers: this computer first, then favorites, then the rest by last use; computers of
`~/.ssh/config` among them. A row shows the name, its address, how it is reached and when it was
last used; its actions appear on hover and by keyboard. Its sheet (Edit) holds the name, user,
port, key, saved password and tunnels; an SSH alias is written back to `~/.ssh/config`.

The gear opens Settings: Appearance, Connections, SSH keys, Passwords, Backup, Extensions, Parts, About.

In a workspace, `+` opens Quick open: the same field and computers, filtered as one types; the
arrow keys pick a computer and Enter opens it with the last action chosen.

## The computers list

```
Computer { address, port, name, favorite, last_used, in_ssh_config, tunnels: [Tunnel] }
Tunnel   { kind: Local | Remote | Socks, port, dest, start_with_app }
```

The address is how it is reached and what it is known by: an alias of `~/.ssh/config` (whose host,
user, port and key stay there), `user@host`, or `sshremote://ID@RELAY`. It is kept in
`computers.json` in the settings folder; `~/.ssh/config` aliases are read live and merged by
address. The older `recent.txt`, `favorites.txt` and `seen.txt` are read once into it.
Passwords stay in the system's password store, keyed by the computer's address. The window, the
web gateway and the terminal picker all read this one list.

## Who comes in by ID

The viewer speaks first: two bytes of length, whose top bits say a one-time password (0x8000) or
none at all (0x4000, a request), then its SPAKE2 message. The agent answers with its own, made with
the password that kind names; then each proves the key with a sealed confirmation, the viewer
first, so a guess is counted before the agent says anything about it.

A request's password is public ("sshremote request"), so what stands between the two is the
six-digit code both screens show, from the key (HKDF, "sshremote code"). For that to hold, the
viewer sends only the SHA-256 of its message first and shows the message once it has the
agent's: someone in the middle has to pick its own part before it sees the other, and cannot
search for one that makes the two codes match. The agent takes the request (one at a time, five
seconds after the last, held at most 70 s while the person decides) when the hash comes, so
stopping short counts as a try. Until the person lets them in, nothing about the computer's
addresses goes out: its offer of a straight path waits for the first 32 KB of the session, which
only a screen let in sends.

A computer can list the addresses viewers may come from. Through the relay (1.2 and later) it is
told, before each call, where the relay sees the viewer from (`from NONCE ADDRESS`, a line older
agents pass over); a viewer from elsewhere is answered 0xfffe in place of the agent's message
and told why. Without the line (an older relay) nobody comes in past a list. A change of the
settings ends the sessions it would no longer let in. The list adds to the password, it does not
stand in for it.

The computer's own line to the relay is sealed (relay 1.3 and later): it opens with `secure E`, a
fresh X25519 key, the relay answers with a fresh key of its own and its lasting key, and every
line after that (`listen ID TOKEN`, `from`, `call`, the pings) goes as a ChaCha20-Poly1305 frame
under keys drawn from both exchanges (`relaylink`). The computer knows the public relay's lasting
key from the app and keeps another relay's from its first visit; a relay that shows another key,
or stops sealing once it did, is refused. Nobody in between can then read the token that holds
the ID, or write the address a viewer is seen from. The viewers' connections and the computer's
answering ones carry only what both ends already seal themselves.

## Teams

A computer in a team (`docs/team.md`) takes one more kind of viewer: the top bit 0x2000 of the
first length says a team ticket follows, the ticket's JSON as sent by the team server, and the
SPAKE2 exchange runs with the ticket's tag (HMAC-SHA256 under the team key only the computer and
its team server hold) as the password. The computer makes the tag itself from what it was sent,
so a ticket for another computer, an old one or a forged one fails as a wrong password would,
and then asks for the viewer's device key (the `WHO` step) and takes only the one the ticket
names. The rights are the ticket's within the team's policy for that computer; a policy can turn
passwords and requests off, and then a viewer that gives one is answered 0xfffd and told to sign
in to the team. The team is kept in the remote access settings (machine-wide on Windows), where
only who may change remote access can join or leave, and the service reads its policy every
minute, with the audit log's events.

## Straight paths by ID (NAT hole punching)

A session by ID starts on the relay. After the password check an agent that may go straight
(`remote-access straight`, on by default) sends one empty sealed frame, which older viewers pass
over. A viewer that may too then sends control frames: sealed like the stream's, in the same
order, with the top bit of the length set, and sent only to a side known to read them.

1. Each side binds a UDP socket for IPv4 and, where it has IPv6, one for IPv6, and asks the
   relay, on UDP at the relay's port, where it sees the IPv4 one from (`sshremote-addr 1 NONCE`,
   answered with the address and port; the relay answers 20 a second per address, never more
   bytes than asked).
2. `offer TAG FIRST ADDRESS...` (viewer) and `answer ADDRESS...` (agent): the router's address
   and the computer's own, IPv6 ones included (no router changes those; the one it sends from to
   the internet first, a temporary one where those are used), and an 8-byte tag for the UDP
   packets.
3. Both probe all of the other's addresses (and any address a probe came from). The side named
   FIRST probes at once, the other a second later or when it first hears a probe, so a router
   never sees an answer before its own side sent: a Linux router answering a stray keeps it as a
   flow and moves its side to another port, and some routers drop the mapping. IPv6 needs the
   same: its routers have no NAT but a firewall that lets in only what its side began. The viewer
   names the path (one on a private network if one answered in 100 ms, else IPv6, else IPv4) and
   the agent takes it. Six seconds a try, each on new ports: the viewer first, then the agent,
   then both, whose IPv4 probes die two hops out for 0.6 s (past their own router, not as far as
   the other's) before going all the way.
4. Each side then writes `move` on the relay and its frames from there on onto the UDP stream; a
   reader that reads `move` reads on from the UDP stream. Once both moved the relay's connection
   is shut.

The UDP stream (`udp`) numbers packets of at most 1180 bytes and acknowledges ranges: losses are
found by later packets arriving (by time and by count) and by timeouts, a lone tail packet is sent
again early, the window halves on loss and grows as TCP's, and the receiver's room limits the
sender. Every packet carries the tag; twenty seconds of nothing ends it, as the session's own
idle limit does, and a viewer whose straight path was lost uses the relay for that ID for ten
minutes. A viewer that named a path waits three seconds more for its answer, since the agent
moves on the naming; an agent that ends delivers what it wrote (why it ended) before the end. The web gateway, beside the
relay, does not look for one.

## Order of work

1. One edition: remove the provider plumbing, the Terminal edition's branches and the three packs
   that duplicate built-in parts.
2. The computers list and tunnels as data.
3. The home window, Settings and Quick open.
4. Tunnels in the window.
5. Site, registry, release scripts and README for one download.
6. Tests in the private GNOME session and on Windows, then a release.

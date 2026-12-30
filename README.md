# OpenDesk

An open-source remote desktop application for Windows and Linux, inspired by AnyDesk.
OpenDesk streams one machine's screen to another and sends mouse and keyboard input back.

![OpenDesk on your computer shows the screen of another computer. Your mouse and keyboard control it, and files can be copied both ways.](docs/images/overview.png)

## Download

| System | Version 1.0.0 |
|--------|---------------|
| Ubuntu 26.04 or newer, 64-bit | [opendesk_1.0.0_amd64.deb](https://github.com/isheikh03/OpenDesk/releases/download/v1.0.0/opendesk_1.0.0_amd64.deb) |
| Ubuntu 24.04, 64-bit | [opendesk_1.0.0_amd64_ubuntu24.04.deb](https://github.com/isheikh03/OpenDesk/releases/download/v1.0.0/opendesk_1.0.0_amd64_ubuntu24.04.deb) |
| Windows, 64-bit | [OpenDesk-1.0.0-x86_64.exe](https://github.com/isheikh03/OpenDesk/releases/download/v1.0.0/OpenDesk-1.0.0-x86_64.exe) |

[All versions](https://github.com/isheikh03/OpenDesk/releases) · [Checksums](https://github.com/isheikh03/OpenDesk/releases/download/v1.0.0/SHA256SUMS)

## Using OpenDesk

OpenDesk lets you see and control another computer on your own network. There's no server, no account and no internet connection involved.

### Install

On Linux, install `opendesk_<version>_amd64.deb` by opening it in your software installer. Then sign out and back in once, so that remote control is allowed. OpenDesk appears in your applications menu.

If you're building the package yourself, see [Building the installer](#building-the-installer).

**On Windows**, there's nothing to install: run `OpenDesk-<version>-x86_64.exe`. Windows may warn about an unrecognised app because the program isn't signed, in which case choose **More info**, then **Run anyway**. To let other computers connect to it, press **Allow through firewall** in OpenDesk and answer Yes to the Windows prompt. This needs administrator permission once per copy of the program, and only allows this program on the local network. Connecting out from Windows doesn't need it. Connections between Linux and Windows have been tested on real computers in both directions.

### Connect

1. Open OpenDesk on both computers.
2. On the computer you want to control, read out its **ID** and **Passcode**.
3. On the other computer, type them under **Connect to another computer** and press **Connect**.
4. On the computer being controlled, press **Accept**. Your desktop may also ask which screen to share.

The ID stays the same. The passcode changes after every session.

### Chat

Both people can send each other messages during a session. On the computer that connected, press **Chat** in the toolbar. The button shows how many unread messages there are, and while you're writing, your keys stay on your computer. On the shared computer, the OpenDesk window shows the conversation for as long as the session lasts, and its taskbar icon flashes when a message arrives while the window is in the background.

Messages are encrypted like the rest of the session, and they aren't saved anywhere: the conversation ends with the session.

### Copying files

During a session, the person who connected presses **Files** in the toolbar. The two computers' folders appear side by side, and **Show screen** goes back to the picture. The session carries on underneath.

- Select files or folders on either side, then press the copy button under them, or drag them onto the other side. The copy goes into the folder open on the other side. Ctrl-click and Shift-click select several, and Ctrl+A selects everything.
- Double-click a folder to go in, and press **Up** or Backspace to go back. **Go to** has the usual places, and the drives on Windows. **New folder** and **Hidden** do what they say, and clicking a column heading sorts by it.
- Progress shows as a single line for each copy, however many files it holds, with a **Cancel** button. Both people can see it, and either can cancel it.
- Nothing is ever replaced. If a name is taken, the copy gets a number added, like `report (1).pdf`. A file that doesn't all arrive is removed. There's no delete or rename here.
- Links inside folders are left out, and the line for that copy says how many.

**What the shared computer's owner controls:** when accepting a connection, they can untick **Let them browse my folders and copy files**. This is enforced by the shared computer. Without it, the other person can't see anything there, and can only send files, which the owner is asked about one by one. A session where the mouse and keyboard aren't allowed never shares folders. While it is allowed, the red bar says so. The person who connected can see everything on the shared computer that its owner's account can. The shared computer can never look through the other person's folders.

The shared computer can still send files with **Send files**, or by dragging them onto its window. The other person presses **Save** for each, or **Save all**, and they go in Downloads. On a Linux computer using Wayland, dragging files in from the desktop doesn't work. On Linux, **Send files** uses `zenity` or `kdialog`, one of which most desktops already have.

Files are encrypted like the rest of the session, and there's no size limit.

### Long sessions

Sessions have no time limit. Both computers show how long the session has been connected: in the toolbar on the computer that connected, and in the red bar on the shared computer. While one runs, a Windows computer being shared stays awake and doesn't lock itself when idle.

If its screen does lock, or a UAC prompt or Ctrl+Alt+Del screen appears, Windows stops anything from seeing or controlling that screen. The session stays connected: the other computer shows a dimmed picture, and it comes back by itself once someone at the computer unlocks it or answers the prompt. Remote unlocking isn't possible. Closing a laptop's lid or choosing Sleep still sleeps the computer, which ends the session after a while.

### Copy and paste

While connected, text you copy on one computer can be pasted on the other, up to 1 MB. Images and files aren't shared.

- The computer being controlled decides, with **Share copy and paste with them** on the Accept prompt.
- Only copies made during the session are shared, never what was already on your clipboard.
- The viewing computer only sends a copy while its OpenDesk window has focus. Something you copy in another app goes across when you click back into OpenDesk, if it's still your latest copy.
- Everything you copy on the shared computer goes to the viewer while connected, which includes passwords from a password manager. Untick the box if that matters.

### Recent connections

Computers you've connected to are listed at the bottom of the home screen, newest first, up to 20. **Connect** fills in the ID and puts the cursor in the passcode box. The three-dot button next to it has two more options. **Rename** gives it a name of your choosing, which is kept when you reconnect; saving a blank name goes back to the computer's own name. **Remove** takes it off the list straight away.

The list only holds IDs, names and when you last connected, never passcodes. It's stored in `~/.config/opendesk/recent.json`.

While a session runs, a red bar on the shared computer says who is connected, with a **Disconnect** button. The other computer has **Full screen** and **Disconnect** at the top.

### If it can't connect

| Message | What to do |
|---------|------------|
| No computer with that ID answered | Check the ID, that OpenDesk is open on the other computer, and that both are on the same network. If the other computer runs Windows, press **Allow through firewall** in OpenDesk on it. Guest Wi-Fi often blocks devices from seeing each other. |
| The passcode isn't right | Check it on the other computer. It changes after every session. |
| Too many wrong passcodes | Wait a few minutes and use the new passcode shown on the other computer. |
| "Remote control isn't set up" on the shared computer | Sign out and back in. The screen can still be shared without it. |

### How your connection is protected

- **The passcode is never sent.** SPAKE2 proves both sides know it and creates the encryption key, so someone watching the network can't read the session or test guesses offline.
- **Everything is encrypted** with ChaCha20-Poly1305, and tampered messages end the session.
- **You decide.** Even with the right passcode, nothing is shared until you press Accept, and no answer within 60 seconds counts as a refusal. Capture and input can't start before that: the code that runs them is only reached after you accept.
- **Guessing is slowed down.** The passcode is 4 digits, so it relies on this. Five wrong tries change the passcode and pause connections for 30 seconds, and each further pause doubles, up to 15 minutes. Someone guessing can also trigger these pauses on purpose, which blocks real connections until they stop.

Limits to be aware of: 4 digits are only 10,000 possibilities, so a patient guesser on your network could eventually get one right. They would still need you to press Accept, so don't accept requests you aren't expecting. This cryptography hasn't had an independent review, and the SPAKE2 library's authors note that it hasn't been independently audited either. The ID and the fact that OpenDesk is running can be discovered by anyone on your network who knows or guesses the ID. Anyone you accept can do anything you could do at that computer, so only accept people you trust.

---

## For developers

> The sections below cover the development tools: `opendesk-agent` and `opendesk-viewer` (command-line, for TCP and WebRTC) and `opendesk-server` (signaling). **Those tools have no password**: anyone with their session code can see and control the host (see [Security](#security)). The desktop app above doesn't use them, and is the recommended way to use OpenDesk.

## Architecture

```
          HOST (agent)                                   CLIENT (viewer)
 ┌──────────────────────────────┐                ┌──────────────────────────────┐
 │ ScreenCapturer ──► Encoder ──┼──► Transport ──┼──► Decoder ──► window (blit) │
 │                              │                │                              │
 │ InputInjector ◄──────────────┼─── Transport ◄─┼──── winit input events       │
 └──────────────────────────────┘                └──────────────────────────────┘
                     ▲                                  ▲
                     └──────── signaling server ────────┘   (M4: SDP/ICE only, never media)
```

Each platform-dependent piece is a trait. Each OS has its own implementation, selected with
`#[cfg(target_os = ...)]` inside the crate. A factory function (`create_capturer()`,
`create_injector()`) returns `Box<dyn Trait>`, so `agent` and `viewer` never name an OS-specific type.

| Crate              | Role                                                            |
|--------------------|-----------------------------------------------------------------|
| `crates/capture`   | `Frame`, `PixelFormat`, `ScreenCapturer`: Wayland (portal + PipeWire), X11, Windows (DXGI) |
| `crates/input`     | `InputEvent`, `InputInjector`, key codes, pointer mapping + Linux (uinput) / Windows (SendInput) |
| `crates/codec`     | `Encoder` / `Decoder` traits; H.264 (OpenH264) and zlib         |
| `crates/transport` | `Transport` trait, wire protocol, TCP and WebRTC                |
| `crates/signaling` | Messages between clients and the signaling server               |
| `crates/session`   | Host and viewer session logic as a library, and host consent     |
| `crates/app`       | The desktop app, `opendesk`                                      |
| `crates/agent`     | Host binary `opendesk-agent`                                    |
| `crates/viewer`    | Client binary `opendesk-viewer`                                 |
| `server`           | Signaling server `opendesk-server`                              |

### Roadmap

0. Scaffold ✅
1. LAN screen share (Wayland / X11 / DXGI capture, zlib frames over TCP) ✅
2. Remote input (uinput / SendInput) ✅
3. H.264 encoding and latency measurement ✅
4. WebRTC and a signaling server ✅
5. (TURN relay: skipped for now, as it's only needed across the internet)
6. Desktop app with ID, passcode and host-side consent ✅
7. Security hardening and file transfer

### Screen capture backends

| Session | Backend | Notes |
|---------|---------|-------|
| Linux, Wayland | xdg-desktop-portal ScreenCast + PipeWire | The desktop asks which screen to share when a viewer connects. The cursor is included. |
| Linux, X11 | Core `GetImage` via `x11rb` | No prompt. The cursor is not drawn yet. |
| Windows | DXGI Desktop Duplication | Primary monitor only. |

The backend is chosen automatically. A session counts as Wayland if `WAYLAND_DISPLAY` is set or `XDG_SESSION_TYPE=wayland`.

### Protocol

Every message starts with a 4-byte magic, `O D <kind> 1`. Integers are big-endian.

```
frame, agent -> viewer:        "ODF2" | codec u8 | capture_us u64 | latency_us u32 | payload_len u32 | payload
input, viewer -> agent:        "ODI1" | event u8 | a i32 | b i32
frame shown, viewer -> agent:  "ODS1" | capture_us u64
clipboard, either way:         "ODC1" | length u32 | UTF-8 text
hello, viewer -> agent:        "ODH1" | machine fingerprint, 32 bytes
```

`codec` is 0 for zlib or 1 for H.264, and the viewer follows it, so the choice is made only on the agent. A zlib payload is `width u32 | height u32 | format u8 | zlib data`. An H.264 payload is an Annex B bitstream.

`ODF2` replaced Milestone 1's `ODF1` frame header, so agents and viewers from before Milestone 3 can't talk to newer ones.

Input events:

| event | meaning | a | b |
|-------|---------|---|---|
| 0 | mouse move | x (remote frame pixel) | y (remote frame pixel) |
| 1 | mouse button | 0 left, 1 right, 2 middle, 3 back, 4 forward | pressed (0 or 1) |
| 2 | scroll, in 1/120ths of a notch | dx, positive is right | dy, positive is up |
| 3 | key | key code (Linux evdev number) | pressed (0 or 1) |

Sizes are validated before allocating, zlib decompression stops at the size the payload promised, and malformed input ends the session.

### How WebRTC connections work

1. The agent registers a session code with the signaling server and waits.
2. A viewer joins with that code. The server relays the SDP offer and answer and the ICE candidates between them, as JSON it doesn't read.
3. ICE finds a path, using a STUN server to discover each side's public address, and DTLS encrypts it.
4. Both sides leave the signaling server, which frees the code. Video and input never pass through it.

Messages travel on two reliable, ordered data channels, `video` and `input`, so a video backlog can't hold up a click. Each is split into 16 KB pieces. A media track would suit lossy networks better, but needs its own jitter and keyframe handling.

### Staying current on slow links

The viewer confirms the frames it shows. The agent uses that to limit the data in flight to what the measured delivery rate can carry in `1.5 x baseline latency + 150 ms`. When there's no room, it waits and captures a fresh frame, so a slow link means fewer frames rather than an ever-older picture. Every 10 seconds the queue is allowed to drain and one frame is timed alone to re-measure the baseline, which causes a brief pause on long paths. This applies to TCP as well.

The H.264 bitrate itself doesn't adapt yet, so on a slow link the picture stays sharp but updates less often.

### How latency is measured

The two machines' clocks needn't agree. The agent stamps each frame with its own clock, the viewer echoes the stamp (`ODS1`) once the frame has been submitted for display, and the agent takes the difference. It then sends its latest result in later frame headers, so both programs print the same number.

| Included | Not included |
|----------|--------------|
| Encoding, network both ways, decoding, drawing | Reading the screen: the stamp is taken when the capturer hands the frame over. See the separate `capture` figure on X11. |
| | Time from the compositor to the capturer on Wayland, and the monitor's own refresh on the viewer |

### Where hardware encoders would plug in

As further `Encoder` / `Decoder` implementations in `crates/codec`, selected in `create_encoder` and given their own `CodecKind` only if the bitstream differs: **NVENC or VAAPI** on Linux, **Media Foundation or NVENC** on Windows. They'd also replace the BGRA to I420 conversion, since they usually take NV12 in a GPU surface.

### How the pointer is aimed

1. The viewer converts its window position to a pixel of the remote frame, accounting for scaling and the bars around the image when the aspect ratios differ.
2. The agent converts that pixel to a position on the whole desktop. An absolute pointer spans all monitors while the frame shows one, usually at a different scale.

For step 2 on Wayland, the portal reports where the shared monitor is, and GNOME's `org.gnome.Mutter.DisplayConfig` reports the desktop's size. On other Wayland desktops the size isn't available, so the agent prints a note and pointer positions are only right with a single monitor.

Keys are sent by physical position, so the **host's** keyboard layout decides what they type.

### Desktop app

The app is built with egui on winit and wgpu, as one window and one event loop. It uses raw key events, so left and right modifiers and the Super key work, and video goes straight into a GPU texture. Tauri was the original plan, but it would have meant pushing video through a web view, and it doesn't deliver physical key events.

- **Discovery:** the viewer broadcasts the ID on UDP port 47101, and if that gets no answer within 0.4 seconds, also asks each address on the local network directly, because a firewall on the viewer would drop the answer to a broadcast. The computer with that ID replies with its TCP port, normally 47100. Replies aren't trusted: a fake one can only lead to a failed passcode handshake.
- **Handshake:** see `crates/transport/src/secure.rs`. Handshakes run one at a time, so guesses can't be made in parallel.
- **Consent:** see `crates/session/src/consent.rs`.

## Building

Requires a recent stable Rust toolchain, a C compiler, and the PipeWire headers (the Linux capture backend binds to them). On Debian/Ubuntu:

```bash
sudo apt install build-essential pkg-config libclang-dev libpipewire-0.3-dev nasm
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

```bash
cargo build --workspace --release
cargo test --workspace
```

Use `--release` for real use: encoding is much slower in debug builds.

**Install `nasm` before the first build.** Without it OpenH264 still builds, with no warning, but loses its SIMD code, and encoding takes up to 2.5 times as long. If you built without it, install it and run `cargo clean -p openh264-sys2`, then build again.

### Building the installer

```bash
packaging/build-deb.sh
```

This creates `dist/opendesk_<version>_<arch>.deb`. It only works on the same or a newer Ubuntu or Debian version than the one that built it, so build on the oldest you need to support.

The package adds a udev rule that lets the person signed in at the computer create virtual input devices. That applies to any program they run, not just OpenDesk. If `ufw` is active, it also allows ports 47100/tcp and 47101/udp from private network ranges only. Removing the package removes both.

### Building for Windows

This cross-compiles on Linux and creates `dist/windows/OpenDesk-<version>-x86_64.exe`. The one-time setup is at the top of the script.

```bash
packaging/build-windows.sh
```

### Publishing a version

1. Set the new version in `Cargo.toml`, update the links under [Download](#download), and commit.
2. Build the packages as above and test them. Build the `.deb` a second time on Ubuntu 24.04, for example in a container, and add `_ubuntu24.04` to the end of its name.
3. On the `downloads` branch, add a folder named after the version, such as `1.0.1`, with both `.deb` files, the `.exe`, their `SHA256SUMS`, and `NOTES.md` with what changed. Push it.
4. Tag the commit from step 1 and push the tag: `git tag -a v1.0.1 -m "OpenDesk 1.0.1"`, then `git push origin v1.0.1`.

GitHub then checks the files against their checksums and publishes the release with them.

### Comparing the codecs

To compare the codecs on this machine, with no display or network involved:

```bash
cargo run --release -p opendesk-codec --example codec_bench
```

## Running

On the machine being shared:

```bash
./target/release/opendesk-agent --bind 0.0.0.0:9000
```

On the machine viewing it:

```bash
./target/release/opendesk-viewer --connect <AGENT_IP>:9000
```

`--bind` defaults to `127.0.0.1:9000`, which only accepts viewers on the same machine. The agent exits when the viewer disconnects, or when sharing is stopped from the desktop.

| Agent flag | Effect |
|------------|--------|
| `--bind ADDR` | Accept a direct TCP connection on this address. The default, unless `--signaling` is given. |
| `--signaling URL --code CODE` | Use WebRTC through this signaling server. The viewer takes the same two flags. |
| `--stun URL` | STUN server, `stun:stun.l.google.com:19302` by default. Can be repeated. The viewer has this too. |
| `--no-stun` | Don't use STUN, so only addresses the machine already has will work. The viewer has this too. |
| `--codec h264\|zlib` | Video codec, `h264` by default. The viewer follows automatically. |
| `--fps N` | Maximum frames per second, 30 by default. |
| `--bitrate-kbps N` | H.264 target bitrate. By default it's 0.1 bits per pixel per frame, about 6.2 Mbit/s at 1080p30. |
| `--view-only` | Share the screen but ignore all input. Needs no input permissions. |
| `--log-input` | Print input events instead of injecting them. Needs no input permissions. |

If a firewall is on, allow the port only for the viewer, for example `sudo ufw allow from <VIEWER_IP> to any port 9000 proto tcp`.

### Input permissions (Linux)

`/dev/uinput` is normally root-only. Don't run the agent with `sudo` on Wayland: a root process can't reach your desktop session's screen-share portal. Grant the logged-in desktop user access instead:

```bash
echo 'KERNEL=="uinput", MODE="0660", TAG+="uaccess", OPTIONS+="static_node=uinput"' \
  | sudo tee /etc/udev/rules.d/70-opendesk-uinput.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --name-match=uinput
```

Then check with `getfacl /dev/uinput`, which should list your user. If it doesn't, log out and back in or reboot.

This lets **any program you run** in your desktop session create virtual input devices and so type and click as you. To undo it, delete that file and reboot.

To check that injection works without a second computer, click into an empty text editor after starting this. It moves the pointer around the whole desktop, then types `opendesk`:

```bash
cargo run --release -p opendesk-input --example inject_demo
```

### Connecting across networks

Start a signaling server, or see [Running the signaling server](#running-the-signaling-server). For a local test:

```bash
./target/release/opendesk-server
```

Pick a long random code, for example with `openssl rand -hex 8`. Then, on the machine being shared:

```bash
./target/release/opendesk-agent --signaling wss://signal.example.com --code YOUR_CODE
```

And on the machine viewing it:

```bash
./target/release/opendesk-viewer --signaling wss://signal.example.com --code YOUR_CODE
```

For the local server, use `ws://127.0.0.1:8080` as the address. Each code works for one session: the agent exits when the viewer leaves.

**Direct connections work on many networks, but not all.** STUN lets most home and office routers connect. Carrier-grade NAT, symmetric NAT and strict firewalls can block it, and then both sides report that no direct connection could be made after up to 30 seconds. The relay that handles these networks arrives in Milestone 5.

The STUN server sees each side's public IP address, as does the other side of the session.

### Testing on one machine

When the viewer is on the same machine as the agent, the agent **disables input**, because injected keys and clicks would land back in the viewer and repeat forever. Over TCP it compares addresses, which means connections through an SSH tunnel count as local. Over WebRTC the viewer first sends a hash of the OS machine id, salted with the session code, and the agent ignores all input until it arrives. So:

- To see frames and watch input events arrive, run the agent with `--log-input` and the viewer with `--connect 127.0.0.1:9000`. You'll see a "hall of mirrors" effect, because the viewer window is on the shared screen.
- To test real remote control, run the viewer on a second computer or a VM.

Both programs print fps and latency every 5 seconds. At startup you'll see one `[OpenH264] Warning: bEnableFrameSkip = 0, bitrate can't be controlled...` line. It's expected: see [Performance](#performance).

## Running the signaling server

It needs very little: the smallest VPS will do, as it only handles short text messages and carries no video. No UDP ports are needed on the server, because peers connect to each other.

| Needed | Why |
|--------|-----|
| A domain name pointing at the VPS | TLS certificates are issued for names |
| TCP 443 open | `wss://` signaling |
| TCP 80 open | Certificate issuance and renewal |

`opendesk-server` itself speaks plain WebSocket, so put a TLS reverse proxy in front of it. Caddy is the simplest, since it gets and renews certificates by itself. Build the server (it has none of the desktop dependencies):

```bash
cargo build --release -p opendesk-server
sudo cp target/release/opendesk-server /usr/local/bin/
```

`/etc/caddy/Caddyfile`:

```
signal.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

`/etc/systemd/system/opendesk-server.service`:

```ini
[Unit]
Description=OpenDesk signaling server
After=network.target

[Service]
ExecStart=/usr/local/bin/opendesk-server --bind 127.0.0.1:8080 --behind-proxy
DynamicUser=yes
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```bash
sudo apt install caddy
sudo systemctl enable --now opendesk-server
sudo systemctl reload caddy
sudo ufw allow 80/tcp && sudo ufw allow 443/tcp
```

Use `--behind-proxy` only behind a proxy that sets `X-Forwarded-For`, as clients could otherwise forge it to dodge the rate limit. Without it behind a proxy, all clients would share one rate limit.

The server keeps sessions in memory only and doesn't log session codes. It refuses codes under 8 characters, allows 10 failed joins per address per minute, and gives the same reply for a wrong code as for one already in use.

## Performance

Measured on an Intel Core Ultra 5 225U (14 threads), with `nasm`.

Over a simulated network (`tc netem` on one machine), at 1920x1080 with a 30 fps cap. "Scrolling" is hard-edged content that wants about 20 Mbit/s:

| Link | Content | Transport | fps | Bandwidth | Latency |
|------|---------|-----------|-----|-----------|---------|
| No impairment | Scrolling | WebRTC | 28.9 | 20.6 Mbit/s | 36.5 ms |
| 200 ms round trip | Scrolling | WebRTC | 29.3 | 20.9 Mbit/s | 237 ms |
| 5 Mbit/s, 50 ms round trip | Scrolling | WebRTC | 5.1 | 3.7 Mbit/s | 372 ms |
| 30 ms round trip, 0.1% loss | Scrolling | WebRTC | 15.3 | 10.9 Mbit/s | 177 ms |
| 50 ms round trip, 1% loss | Scrolling | WebRTC | 4.7 | 3.4 Mbit/s | 996 ms |
| 50 ms round trip, 1% loss | Scrolling | TCP | 4.4 | 3.2 Mbit/s | 210 ms |
| 50 ms round trip, 1% loss | Small moving object | WebRTC | 27.6 | 0.1 Mbit/s | 85 ms |

Packet loss is the weak spot, as reliable delivery has to wait for retransmissions, and SCTP recovers its sending rate slowly. Light content is barely affected. These figures come from simulation, not real internet paths.

End to end at 1920x1080, 30 fps cap, over X11 on virtual displays with software rendering, agent and viewer on one machine (so no real network):

| Content | Codec | fps | Bandwidth | Encode | Decode | Latency |
|---------|-------|-----|-----------|--------|--------|---------|
| Small moving object | H.264 | 29.6 | 0.1 Mbit/s | 9.8 ms | 3.7 ms | 23.8 ms |
| Small moving object | zlib | 29.9 | 10.4 Mbit/s | 2.6 ms | 2.7 ms | 16.2 ms |
| Scrolling colour bars | H.264 | 28.7 | 20.5 Mbit/s | 18.7 ms | 6.9 ms | 35.5 ms |
| Scrolling colour bars | zlib | 29.5 | 71.6 Mbit/s | 5.9 ms | 5.9 ms | 22.8 ms |
| Full-screen noise (worst case) | H.264 | 18.7 | 203 Mbit/s | 41.5 ms | 34.6 ms | 87.5 ms |

The latency column excludes screen capture, which added about 10 ms here, and any network. These are test patterns rather than real desktops, and flat colour bars suit zlib unusually well. On a real Wayland desktop, the capture path and hardware differ, so compare with the numbers the programs print.

Encoder alone at 1080p30 on synthetic screens (`codec_bench`):

| Scene | Codec | Encode | Worst frame | Decode | Bandwidth | Quality |
|-------|-------|--------|-------------|--------|-----------|---------|
| Typing | H.264 | 11.0 ms | 27 ms | 2.8 ms | 0.11 Mbit/s | 35.8 dB |
| Typing | zlib, sending every frame | 10.4 ms | 23 ms | 10.4 ms | 124 Mbit/s | lossless |
| Scrolling text | H.264 | 21.9 ms | 103 ms | 4.3 ms | 7.3 Mbit/s | 44.1 dB |
| Scrolling text | zlib | 9.7 ms | 10 ms | 10.0 ms | 124 Mbit/s | lossless |
| Full-screen video | H.264 | 11.8 ms | 20 ms | 5.9 ms | 6.4 Mbit/s | 29.8 dB |
| Full-screen video | zlib | 49.2 ms | 55 ms | 29.6 ms | 795 Mbit/s | lossless |

**The bitrate is a target, not a limit.** Quality is capped first, to keep text readable (see `MAX_QP`), so hard content can exceed it. Letting OpenH264 enforce the limit by skipping frames dropped 27 of 40 scrolling frames in testing. Static text also keeps whatever quality its first frame had, since unchanged screens aren't re-encoded. For pixel-perfect text on a fast LAN, use `--codec zlib`.

## Security

Until the security milestones land, there is **no password**.

**Over WebRTC**, the session code is the only thing protecting a session. Anyone who has it while the agent is waiting can **watch the screen and fully control the computer**, including typing commands as you. Treat it like a password: make it long and random, share it privately, and use `--view-only` if you don't need control. Video and input are encrypted peer-to-peer with DTLS.

Use `wss://`, because over `ws://` the code can be read on the network, and both programs warn about this. Whoever runs the signaling server sees session codes and IP addresses. They could also intercept a session by tampering with the connection details it relays, because nothing yet checks that both sides have the same key. Only use a server you trust. Milestone 7 adds that check.

**Over direct TCP** there's also no encryption: anyone who can reach the port becomes the viewer, and anyone on the network path can read the stream, including what you type. Only use `--bind 0.0.0.0` on a network you trust, limit the port to the viewer's address with a firewall, and never expose it to the internet.

On Wayland, the desktop's prompt is an additional check before sharing starts, but it doesn't say who is connecting.

Two safeguards exist today. Input stays off until the host has approved sharing, so a viewer can't click its own approval. Keys and buttons still held when a viewer disconnects are released on the host. If a viewer crashes rather than closing, that takes up to about 15 seconds over WebRTC, which is how long a dead connection takes to detect.

## Known limitations

- H.264 is software-only so far, and 4:2:0 chroma softens coloured text.
- OpenH264 is compiled from source here. As I understand it, Cisco's offer to cover H.264 patent royalties applies only to its own prebuilt binaries, so check this before distributing builds.
- One viewer per agent run, and one monitor.
- UDP socket buffers are requested at 4 MiB, but the OS may grant less, and long paths then suffer. On Linux, check `sysctl net.core.rmem_max` and raise it if it's much smaller.
- The viewer sends only the input it receives. Shortcuts your own desktop handles first, such as Alt+Tab or the Super key, stay local.
- The viewer shows both its local cursor and the remote one in the picture, slightly apart because of latency.
- On Windows, injection can't reach elevated apps or the UAC and lock screens.
- The desktop app must be open to receive connections, and Wayland's own screen-sharing prompt appears for each session.
- The Windows version is a single unsigned program with no installer. Windows blocks remote input into apps running as administrator and on UAC and lock screens.

## License

AGPL-3.0-or-later. See [LICENSE](LICENSE).

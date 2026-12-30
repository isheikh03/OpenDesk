The first version of OpenDesk: see and control another computer on your own network with its ID and passcode. There's no server, account or internet connection involved.

### Download

| System | File |
|--------|------|
| Ubuntu 26.04 or newer, 64-bit | `opendesk_1.0.0_amd64.deb` |
| Ubuntu 24.04, 64-bit | `opendesk_1.0.0_amd64_ubuntu24.04.deb` |
| Windows, 64-bit | `OpenDesk-1.0.0-x86_64.exe` |

**Linux:** open the `.deb` in your software installer, then sign out and back in once so that remote control is allowed. On systems older than Ubuntu 24.04, build it from the source.

**Windows:** there's nothing to install, just run the `.exe`. The program isn't signed, so Windows may warn about it. Choose **More info**, then **Run anyway**. To let others connect to that computer, press **Allow through firewall** in OpenDesk.

Both computers need OpenDesk open and must be on the same network.

### What it does

- Live screen with mouse and keyboard control, between Linux and Windows in both directions
- Encrypted sessions that start only after the person at the shared computer accepts
- Separate choices for control, copy and paste, and file access
- File manager with both computers' folders side by side
- Text chat, a shared clipboard for text, and a list of recent connections

### Good to know

- Only the primary monitor is shared on Windows.
- Windows doesn't allow remote control of programs running as administrator, or of the UAC and lock screens.
- The encryption hasn't had an independent review. Only accept requests that you're expecting.

`SHA256SUMS` has the checksums of all the files.

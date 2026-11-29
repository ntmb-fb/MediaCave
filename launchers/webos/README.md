# Bui’s Media Cave — LG webOS Launcher (Zero Rooting)

Thin hosted web app (`.ipk`) that launches your NAS `/tv` Cinema UI true full-screen on your **LG C1** without any browser chrome or rooting.

Because the UI itself is served from `http://<nas>:8090/tv`, you only sideload this tiny app **once** — every future UI improvement appears automatically.

## 1-Time Install (No Rooting)

Pre-built `com.buimediacave.tv_1.0.0_all.ipk` packages are attached to every [GitHub release](https://github.com/ntmb-fb/MediaCave/releases) (or you can install from this folder).

1. On your LG C1, open the **LG Content Store**, install **Developer Mode**, sign in with a free LG developer account, and turn **Dev Mode Status** ON (plus **Key Server** ON).
2. On your computer, open **webOS Dev Manager** and connect to your TV using its IP + passphrase.
3. Click **Install** and pick the downloaded `com.buimediacave.tv_1.0.0_all.ipk` from GitHub Releases (or **Install from folder** on `launchers/webos/`).
   - Or via LG webOS CLI:
     ```sh
     ares-package launchers/webos
     ares-install com.buimediacave.tv_1.0.0_all.ipk
     ```
4. Launch **Bui’s Media Cave** on your LG C1. It defaults to `http://192.168.8.26:8090` (or asks for your NAS URL if different).

## Keep Developer Mode Active Automatically

MediaCave has a built-in **LG Developer Mode Auto-Renew** toggle in `/settings` on your NAS:
1. Copy your Dev Mode session token (displayed in **webOS Dev Manager** or via `cat /var/luna/preferences/devmode_enabled` over Dev Mode SSH).
2. Open `http://<nas>:8090/settings` → **LG Developer Mode Auto-Renew**, toggle **Enable auto-renew**, paste your token, and click **Save LG Dev Mode**.
3. MediaCave will automatically call LG’s `ResetDevModeSession.dev` endpoint once every 24 hours from your NAS so the 999-hour timer never expires.

# Bui’s Media Cave — NVIDIA Shield Android TV Launcher (Zero Rooting)

Thin Android TV WebView app (`.apk`) that opens your NAS `/tv` Cinema UI full-screen, bridges **VLC** playback with full **Continue Watching / watched / next-episode** sync back to MediaCave, and connects the Shield's native **voice mic** to **Ask Bui’s Media Cave**.

Because the UI stays on your NAS at `http://<nas>:8090/tv`, you only install this `.apk` **once** — every UI improvement updates automatically without reinstalling.

## Build & 1-Time Install (No Rooting)

Pre-built `buis-media-cave-shield.apk` downloads are attached to every [GitHub release](https://github.com/ntmb-fb/MediaCave/releases). Or to build from source:

1. Build the APK in Android Studio (open `launchers/androidtv/` and click **Build APK**) or with Gradle:
   ```sh
   cd launchers/androidtv
   gradle assembleDebug
   ```
2. On your NVIDIA Shield:
   - Open **Settings → Device Preferences → About → Build** (click 7 times to enable Developer Options).
   - Enable **Network debugging** under **Developer options**.
   - Ensure **VLC** is installed from Google Play.
3. Install once over Wi-Fi from your computer:
   ```sh
   adb connect <SHIELD_IP>:5555
   adb install -r app/build/outputs/apk/debug/app-debug.apk
   ```
4. Launch **Bui’s Media Cave** on your Shield. Press the **Menu** button anytime to change the NAS server URL (defaults to `http://192.168.8.26:8090`).

# Dukkan Games Code Signing & Release Verification Architecture

## 1. Two-Layer Integrity Model

### Layer 1 — Free Cryptographic Ed25519 + SHA-256 (Active Now)
All customer-facing executables, archives, and game-data manifests are verified client-side before execution or extraction using pinned 32-byte Ed25519 public keys:

1. **Unified release keypair (`dukkangames-launcher`, `dukkangames-port`, engine & mods catalogs)**
   - Embedded public key (`3299826fc1020be2880e1586b6224a98c387cfb631d30af138972f2e981fe078`):
     - `C:\DUKKAN\Dukkan-Port-Launcher\dukkangames-port\launcher\src-tauri\dukkan-update-ed25519.pub`
     - `C:\DUKKAN\Dukkan-Port-Launcher\dukkangames-launcher\src-tauri\keys\dukkan-port-release.pub`
   - Signs `SHA256SUMS.txt` (`SHA256SUMS.txt.sig`) for `DukkanGamesLauncher-Setup.exe`, `mods-catalog-v3.json.sig`, and `engine/latest.json.sig` (verified against `dukkan-update-ed25519.pub` / `dukkan-port-release.pub`).
   - GitHub Actions secret (`dukkangames-port` & `dukkangames-launcher`): `RELEASE_SIGNING_PRIVATE_KEY` (PKCS#8 PEM kept strictly outside git, never committed).

2. **`manifest-signing` keypair**
   - Embedded public key (`e9045d10e019b6d7f1129fe7b6cd0bbe3173ba841dc6c60d2feec1581085372b`):
     - `C:\DUKKAN\Dukkan-Port-Launcher\dukkangames-launcher\src-tauri\keys\manifest-signing.pub`
   - Signs `data-manifest.json` (`dukkan-manifest-v2` canonical payload covering `gameId`, `dataVersion`, `totalBytes`, `minClientVersion`, `rootsHash`, and `mirrorsDigest`).
   - Private key custody: `C:\DUKKAN\Private-Data\launcher-keys\manifest-signing.key` (never committed to git).

---

## 2. Layer 2 — Windows Authenticode Signing (CI-Ready Toggle)

While Ed25519 guarantees cryptographic tamper-resistance, Windows Defender SmartScreen displays an "Unknown publisher" warning until binaries carry a trusted OV/EV Authenticode signature (and build SmartScreen reputation, or immediate pass with EV).

Both GitHub Actions workflows contain pre-wired `signtool.exe` steps gated behind repository variable `ENABLE_AUTHENTICODE`:
- `C:\DUKKAN\Dukkan-Port-Launcher\dukkangames-port\.github\workflows\release.yml` (signs `DukkanGamesEngine.exe` and `DukkanGamesPort.exe` BEFORE zipping & computing `SHA256SUMS.txt`, then runs `signtool verify /pa`).
- `C:\DUKKAN\Dukkan-Port-Launcher\dukkangames-launcher\.github\workflows\build-setup.yml` (signs `DukkanGamesLauncher-Setup.exe` AFTER NSIS packaging and BEFORE generating `SHA256SUMS.txt`, then runs `signtool verify /pa`).

### Steps to Enable Authenticode in Production
1. Export your OV or EV Windows Code Signing certificate as a password-protected `.pfx`.
2. Encode to base64 without line breaks:
   ```powershell
   [Convert]::ToBase64String([IO.File]::ReadAllBytes("dukkan-codesign.pfx")) | Set-Clipboard
   ```
3. In both GitHub repositories (`Lhbsh12/dukkangames-port` and `Lhbsh12/dukkangames-launcher`), add repository **Secrets**:
   - `AUTHENTICODE_PFX_BASE64`
   - `AUTHENTICODE_PFX_PASSWORD`
4. Add repository **Variable**:
   - `ENABLE_AUTHENTICODE` = `true`
5. Tag a new release — CI automatically signs, timestamps (`http://timestamp.digicert.com`), runs `signtool verify /pa`, recomputes `SHA256SUMS.txt`, and publishes GitHub Release assets.
6. Update the published SHA-256 hash on `C:\DUKKAN\Website\gta-vi.html` and `C:\DUKKAN\Website\launcher-guide.html` (after pushing/deploying) to match the newly tagged `DukkanGamesLauncher-Setup.exe`.

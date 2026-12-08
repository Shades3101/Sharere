# Signing the installers

Sharere's updates are already signed, with the update key on the owner's
Mac (`scripts/publish-release.sh`). That protects updates. It does not
protect a first install, and it doesn't stop macOS and Windows from
warning about the installers. For that, the installers themselves need to
be signed by a company that macOS and Windows trust.

The release workflow (`.github/workflows/release.yml`) is ready for it.
It only signs when the secrets below are set. Without them it builds
exactly as before. Mac and Windows are separate: you can set up one and
not the other.

Prices and rules change. Things marked *(unverified)* come from memory or
from sellers' pages that may be out of date: check them before you pay.

## What users see

| | Today | Signed |
|---|---|---|
| macOS | "Apple could not verify Sharere is free of malware." The user has to go to **System Settings › Privacy & Security › Open Anyway**. | Opens after the usual "downloaded from the internet" question. Shows your name as the developer. |
| Windows | SmartScreen: "Windows protected your PC", publisher **Unknown publisher**. The user clicks **More info › Run anyway**. Smart App Control on Windows 11 can block it outright. | Publisher shows your name. SmartScreen may still warn for a while: a new certificate has to build up a reputation with downloads (true for every kind of certificate since 2024). |

## macOS: Apple Developer Program

**What to buy:** the [Apple Developer Program](https://developer.apple.com/programs/),
US$99 a year, or the local price in rupees *(unverified: Apple shows it
during sign-up)*. Enroll as an **individual** with your Apple ID (it
needs two-factor authentication). Your own name then shows as the
developer. Enrolling as an organization needs a D-U-N-S number and is
not needed here.

**Get the certificate:**

1. On a Mac, open **Xcode › Settings › Accounts**, add your Apple ID,
   then **Manage Certificates › + › Developer ID Application**. (Or create
   it at [developer.apple.com/account](https://developer.apple.com/account)
   under *Certificates*.)
2. In **Keychain Access**, find *Developer ID Application: Your Name
   (TEAMID)*, right-click it, **Export**, save as a `.p12` file with a
   strong password.
3. Turn it into text for GitHub: `base64 -i Certificate.p12 | pbcopy`
4. Delete the `.p12` file once it is saved in GitHub and in your password
   manager.

**For notarizing**, pick one:

- **Apple ID:** make an app-specific password at
  [account.apple.com](https://account.apple.com) (*Sign-In and Security ›
  App-Specific Passwords*). Your Team ID is on the
  [membership page](https://developer.apple.com/account#MembershipDetailsCard).
- **App Store Connect API key** (does not depend on your Apple ID
  password): in [App Store Connect](https://appstoreconnect.apple.com/access/integrations/api)
  › *Users and Access › Integrations*, make a key with the *Developer*
  role. Note the Issuer ID and the Key ID, and download the `.p8` file
  (you can only download it once).

**GitHub secrets** (repository *Settings › Secrets and variables ›
Actions*):

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | The base64 text of the `.p12` file. |
| `APPLE_CERTIFICATE_PASSWORD` | The password you gave the `.p12` file. |
| `APPLE_SIGNING_IDENTITY` | The certificate's full name, e.g. `Developer ID Application: Your Name (ABCDE12345)`. `security find-identity -v -p codesigning` lists it. |
| `KEYCHAIN_PASSWORD` | Optional. Any random text, for the temporary keychain the build makes. Without it a random one is made. |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | Notarizing with an Apple ID: your Apple ID email, the app-specific password and the Team ID. |
| `APPLE_API_ISSUER`, `APPLE_API_KEY`, `APPLE_API_KEY_P8` | Or notarizing with an API key: the Issuer ID, the Key ID and the whole text of the `.p8` file. Used instead of the Apple ID when all three are set. |

With only the first three, the app is signed but not notarized, and the
build warns. macOS still warns users then, so set up notarizing too.

**What the workflow does:** it imports the certificate into a temporary
keychain, builds both Mac apps (Apple silicon and Intel) with your
identity instead of the ad-hoc one in `tauri.conf.json`, and Tauri sends
each app to Apple for notarizing and staples the ticket to it. The `.dmg`
and the update file (`Sharere-darwin-*.app.tar.gz`) are made from that
signed app. The command-line tool is signed too, but not notarized (Apple
can't staple a ticket to a bare program, so macOS checks it online when it
first runs). The keychain and key files are deleted at the end, even if the
build fails.

**Check a signed build:**

```sh
codesign --verify --deep --strict --verbose=2 /Applications/Sharere.app
codesign -dv /Applications/Sharere.app 2>&1 | grep Authority   # your Developer ID
spctl --assess --type execute --verbose /Applications/Sharere.app
# want: "accepted  source=Notarized Developer ID"
xcrun stapler validate /Applications/Sharere.app                # "The validate action worked!"
```

Once Mac builds are notarized, remove the "Open Anyway" note from the
README's install table.

## Windows: a code-signing certificate

Since June 2023, code-signing certificates can no longer be downloaded as
a file: the private key must stay on a hardware token or in a cloud
service. For a build on GitHub's computers that means a **cloud signing
service**. The workflow supports two:

### Option 1: SSL.com eSigner (open to individuals in India)

[SSL.com](https://www.ssl.com/certificates/code-signing/) sells
*individual validation* (IV) or OV code-signing certificates worldwide,
checked with a government ID, and its eSigner service signs from the
cloud. Costs *(unverified)*: the certificate is roughly US$130-250 a
year, plus an eSigner plan of roughly US$20 a month or more, depending on
how many files you sign. Each release signs about 4 files. Check the
current prices and whether IV is offered to India-based individuals before
buying.

After the certificate is issued, enroll it in eSigner and turn on 2-factor
with an authenticator app. During that setup, SSL.com shows the **TOTP
secret** (the text behind the QR code): save it, the workflow needs it.

| Secret | Value |
|---|---|
| `SSLCOM_USERNAME` | Your SSL.com account username. |
| `SSLCOM_PASSWORD` | Your SSL.com account password. |
| `SSLCOM_TOTP_SECRET` | The eSigner TOTP secret. |
| `SSLCOM_CREDENTIAL_ID` | Optional. Only if your account has more than one certificate. |

The workflow downloads SSL.com's `CodeSignTool` each time
(`https://www.ssl.com/download/codesigntool-for-windows/`). *(Unverified:
that this link gives a zip with `CodeSignTool.bat` inside. The first
signed release will tell: the setup step stops with a clear error if
not.)*

### Option 2: Azure Artifact Signing (not open to individuals in India today)

Microsoft's service (formerly *Trusted Signing*) is the cheapest, about
US$10 a month for the Basic plan *(unverified:
[pricing page](https://azure.microsoft.com/pricing/details/artifact-signing/))*,
and Tauri documents it. But
[Microsoft's quickstart](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart#prerequisites)
says individual developers must be in the United States or Canada, and
organizations in a short list of countries that doesn't include India
(checked December 2026). It needs a paid Azure subscription. If that
changes:

| Secret | Value |
|---|---|
| `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_TENANT_ID` | An Azure app registration with the *Artifact Signing Certificate Profile Signer* role. |
| `AZURE_SIGNING_ENDPOINT` | Your region's endpoint, e.g. `https://wus2.codesigning.azure.net`. |
| `AZURE_SIGNING_ACCOUNT` | The Artifact Signing account name. |
| `AZURE_SIGNING_PROFILE` | The certificate profile name. |

When both are set up, Azure is used.

### Other options

- **SignPath Foundation:** free signing for open-source projects. Sharere's
  source repository is private, so it doesn't qualify today.
- **Certum (Poland):** sells low-cost certificates, including an
  open-source one, but signing happens through its SimplySign app or a
  card reader, which doesn't fit a GitHub build without extra work
  *(unverified)*.
- **A hardware token** (YubiKey or a CA's USB key): works only on a
  computer the token is plugged into, so it can't sign on GitHub's
  computers.

Any other cloud service can be added in `scripts/sign-windows.ps1`.

**What the workflow does:** Tauri calls `scripts/sign-windows.ps1` for the
app, the installer (`Sharere_*_x64-setup.exe`) and its uninstaller. The
workflow then signs `sharere-cli-windows.exe` the same way. The script
checks each file's signature afterwards and stops the release if a file
isn't signed. The installer is also the Windows update file, so updates get
the same signature.

**Check a signed build:** right-click the `.exe` › **Properties ›
Digital Signatures**: your name should be listed, and **Details** should
say "This digital signature is OK". Or in PowerShell:

```powershell
Get-AuthenticodeSignature .\Sharere_0.4.0_x64-setup.exe | Format-List Status, SignerCertificate
# with the Windows SDK:
signtool verify /pa /v .\Sharere_0.4.0_x64-setup.exe
```

## Updates are separate

Installer signing doesn't replace the update key. The apps only install an
update signed with that key, whatever the installer signature says. Keep
the key and its password as the README describes.

# Signs one Windows file (an .exe) for the release workflow. Tauri runs it
# for the app, the installer and the uninstaller (bundle.windows.signCommand,
# set by the "Signing setup (Windows)" step), and the workflow runs it for
# the command-line tool. See docs/SIGNING.md.
#
#   pwsh -File scripts/sign-windows.ps1 path\to\file.exe
#
# WINDOWS_SIGNING picks the service:
#   azure   Azure Artifact Signing: AZURE_CLIENT_ID, AZURE_CLIENT_SECRET,
#           AZURE_TENANT_ID, AZURE_SIGNING_ENDPOINT, AZURE_SIGNING_ACCOUNT,
#           AZURE_SIGNING_PROFILE
#   sslcom  SSL.com eSigner: SSLCOM_USERNAME, SSLCOM_PASSWORD,
#           SSLCOM_TOTP_SECRET, optional SSLCOM_CREDENTIAL_ID;
#           CODESIGNTOOL_DIR is where CodeSignTool.bat is
# Secrets come from the environment and are never printed.
param([Parameter(Mandatory = $true)][string]$File)
$ErrorActionPreference = 'Stop'

function Need([string]$name) {
    if (-not [Environment]::GetEnvironmentVariable($name)) { throw "sign-windows: $name is not set" }
}

switch ($env:WINDOWS_SIGNING) {
    'azure' {
        'AZURE_CLIENT_ID', 'AZURE_CLIENT_SECRET', 'AZURE_TENANT_ID', 'AZURE_SIGNING_ENDPOINT',
        'AZURE_SIGNING_ACCOUNT', 'AZURE_SIGNING_PROFILE' | ForEach-Object { Need $_ }
        & artifact-signing-cli -e $env:AZURE_SIGNING_ENDPOINT -a $env:AZURE_SIGNING_ACCOUNT `
            -c $env:AZURE_SIGNING_PROFILE -d Sharere $File
    }
    'sslcom' {
        'SSLCOM_USERNAME', 'SSLCOM_PASSWORD', 'SSLCOM_TOTP_SECRET', 'CODESIGNTOOL_DIR' | ForEach-Object { Need $_ }
        $toolArgs = @('sign', "-username=$env:SSLCOM_USERNAME", "-password=$env:SSLCOM_PASSWORD",
            "-totp_secret=$env:SSLCOM_TOTP_SECRET", "-input_file_path=$File", '-override')
        if ($env:SSLCOM_CREDENTIAL_ID) { $toolArgs += "-credential_id=$env:SSLCOM_CREDENTIAL_ID" }
        Push-Location $env:CODESIGNTOOL_DIR
        try { & .\CodeSignTool.bat @toolArgs } finally { Pop-Location }
    }
    default { throw "sign-windows: WINDOWS_SIGNING must be 'azure' or 'sslcom'" }
}
if ($LASTEXITCODE -ne 0) { throw "sign-windows: signing $File failed (exit $LASTEXITCODE)" }

# Some signing tools report success without signing: check the file itself.
$sig = Get-AuthenticodeSignature -FilePath $File
if ($sig.Status -ne 'Valid') { throw "sign-windows: $File is not signed ($($sig.Status))" }
Write-Host "Signed $File ($($sig.SignerCertificate.Subject))"

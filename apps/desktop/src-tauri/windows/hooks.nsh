; Sharere installer hooks: allow Sharere through Windows Firewall on every
; network type (home, work and public, e.g. a cafe) so other laptops can
; reach it, and remove the rule on uninstall. This is safe because only
; paired devices can send; unpaired ones are disconnected before any file
; message is read. "Visible to my devices" hides the laptop from strangers.
;
; Adding a firewall rule needs administrator rights. With a per-user
; install the rule is attempted and, if that fails, Windows shows its
; usual "allow access" prompt the first time Sharere runs instead.

;
; Right-click > Send to > Sharere: Explorer starts Sharere.exe with the
; selected files and folders, and Sharere asks which device to send them
; to (a running Sharere takes them over). Installers also run for updates,
; so existing installs get the shortcut with their next update.
;
; Right-click > Send with Sharere: the same, directly in the menu for files
; and folders (on Windows 11 under "Show more options"). "Player" keeps it
; there when more than 15 items are selected; Explorer then starts Sharere
; once per item, and the running Sharere collects them into one send.

!macro SHARERE_VERB KEY
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\Sharere" "" "Send with Sharere"
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\Sharere" "Icon" "$INSTDIR\Sharere.exe"
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\Sharere" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\${KEY}\shell\Sharere\command" "" '"$INSTDIR\Sharere.exe" "%1"'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Sharere" dir=in action=allow program="$INSTDIR\Sharere.exe" enable=yes profile=any'
  CreateShortCut "$SENDTO\Sharere.lnk" "$INSTDIR\Sharere.exe" "" "$INSTDIR\Sharere.exe" 0 SW_SHOWNORMAL "" "Send with Sharere"
  !insertmacro SHARERE_VERB "*"
  !insertmacro SHARERE_VERB "Directory"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
  Delete "$SENDTO\Sharere.lnk"
  DeleteRegKey HKCU "Software\Classes\*\shell\Sharere"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\Sharere"
!macroend

; "Delete the application data" in the uninstaller: Tauri's part deletes only
; the web view's folder, not Sharere's own (this device's key, pairings,
; settings, logs). By name, because Sharere is installed in that same folder;
; the folder itself goes only when it's empty. src/remove.rs has the same list.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    Delete "$LOCALAPPDATA\Sharere\secret.key"
    Delete "$LOCALAPPDATA\Sharere\secret.tmp"
    Delete "$LOCALAPPDATA\Sharere\devices.json"
    Delete "$LOCALAPPDATA\Sharere\devices.tmp"
    Delete "$LOCALAPPDATA\Sharere\devices.json.corrupt"
    Delete "$LOCALAPPDATA\Sharere\ask_first.json"
    Delete "$LOCALAPPDATA\Sharere\ask_first.tmp"
    Delete "$LOCALAPPDATA\Sharere\settings.json"
    Delete "$LOCALAPPDATA\Sharere\settings.tmp"
    Delete "$LOCALAPPDATA\Sharere\port"
    Delete "$LOCALAPPDATA\Sharere\lock"
    Delete "$LOCALAPPDATA\Sharere\logs\sharere.log.*"
    Delete "$LOCALAPPDATA\Sharere\logs\crash.log*"
    Delete "$LOCALAPPDATA\Sharere\clipboard\Clipboard image *.png"
    ; Not /r: it would also empty the target of a linked folder.
    RMDir "$LOCALAPPDATA\Sharere\logs"
    RMDir "$LOCALAPPDATA\Sharere\clipboard"
    RMDir "$LOCALAPPDATA\Sharere"

    ; The web view's processes end a moment after Sharere. Until then they
    ; hold their files, or write them again after Tauri's part deleted the
    ; folder: go on until it has stayed away for 3 seconds (20 at most).
    StrCpy $R0 0
    StrCpy $R1 0
    ${While} $R0 < 40
      ${If} ${FileExists} "$LOCALAPPDATA\${BUNDLEID}\*.*"
        RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
        StrCpy $R1 0
      ${Else}
        IntOp $R1 $R1 + 1
        ${If} $R1 >= 6
          ${ExitWhile}
        ${EndIf}
      ${EndIf}
      Sleep 500
      IntOp $R0 $R0 + 1
    ${EndWhile}

    ; The key could be held open by another program: say so.
    ${If} ${FileExists} "$LOCALAPPDATA\Sharere\secret.key"
    ${OrIf} ${FileExists} "$LOCALAPPDATA\Sharere\devices.json"
      Sleep 2000
      Delete "$LOCALAPPDATA\Sharere\secret.key"
      Delete "$LOCALAPPDATA\Sharere\devices.json"
      RMDir "$LOCALAPPDATA\Sharere"
      ${If} ${FileExists} "$LOCALAPPDATA\Sharere\secret.key"
      ${OrIf} ${FileExists} "$LOCALAPPDATA\Sharere\devices.json"
        MessageBox MB_OK|MB_ICONEXCLAMATION "Sharere was removed, but this device's key or pairings couldn't be deleted. Delete this folder yourself:$\n$\n$LOCALAPPDATA\Sharere" /SD IDOK
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

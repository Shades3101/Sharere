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

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Sharere" dir=in action=allow program="$INSTDIR\Sharere.exe" enable=yes profile=any'
  CreateShortCut "$SENDTO\Sharere.lnk" "$INSTDIR\Sharere.exe" "" "$INSTDIR\Sharere.exe" 0 SW_SHOWNORMAL "" "Send with Sharere"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
  Delete "$SENDTO\Sharere.lnk"
!macroend

; Sharere installer hooks: allow Sharere through Windows Firewall on
; private (home/work) networks so other laptops can reach it, and remove
; the rule on uninstall. Public networks stay blocked.
;
; Adding a firewall rule needs administrator rights. With a per-user
; install the rule is attempted and, if that fails, Windows shows its
; usual "allow access" prompt the first time Sharere runs instead.

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Sharere" dir=in action=allow program="$INSTDIR\Sharere.exe" enable=yes profile=private,domain'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Sharere"'
!macroend

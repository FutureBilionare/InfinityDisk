; The updater in older releases can leave its WebDAV mount running.
; Pass the path as data, never interpolate the installation directory into code.
!macro NSIS_HOOK_PREINSTALL
  Push $0
  Push $1
  infinitydisk_retry:
  System::Call 'kernel32::SetEnvironmentVariableW(w "INFINITY_VENDOR", w "$INSTDIR\vendor") i.r0'
  StrCmp $0 0 infinitydisk_check
  ; Use CIM across bitness. Process.Path may be null for a 64-bit child.
  nsExec::ExecToLog /TIMEOUT=20000 `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process -Filter 'Name LIKE ''rclone%.exe''' | Where-Object { $$_.ExecutablePath -and [IO.Path]::GetDirectoryName($$_.ExecutablePath) -eq $$env:INFINITY_VENDOR -and $$_.Name -match '^rclone(-[0-9.]+)?[.]exe$$' -and $$_.CommandLine -match ' mount :webdav: [a-z]: --webdav-url=http://127[.]0[.]0[.]1:[0-9]+/' } | ForEach-Object { $$p = Get-Process -Id $$_.ProcessId ; if ((Invoke-CimMethod -InputObject $$_ -MethodName Terminate).ReturnValue -ne 0 -or !$$p.WaitForExit(10000)) { exit 1 } }"`
  Pop $0
  DetailPrint "InfinityDisk: verificacao da unidade anterior ($0)"
  StrCmp $0 1 0 infinitydisk_check
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Nao foi possivel encerrar a montagem anterior. Feche a unidade e tente novamente." /SD IDCANCEL IDRETRY infinitydisk_retry
  Pop $1
  Pop $0
  Abort
  infinitydisk_check:
  StrCpy $1 20
  infinitydisk_probe:
  IfFileExists "$INSTDIR\vendor\rclone-${VERSION}.exe" 0 infinitydisk_ready
  ClearErrors
  FileOpen $0 "$INSTDIR\vendor\rclone-${VERSION}.exe" a
  IfErrors infinitydisk_busy
  FileClose $0
  Goto infinitydisk_ready
  infinitydisk_busy:
  Sleep 500
  IntOp $1 $1 - 1
  IntCmp $1 0 0 0 infinitydisk_probe
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "O Windows bloqueou a gravacao de $INSTDIR\vendor\rclone-${VERSION}.exe. Verifique as permissoes da pasta ou feche a unidade e tente novamente." /SD IDCANCEL IDRETRY infinitydisk_check
  Pop $1
  Pop $0
  Abort
  infinitydisk_ready:
  Pop $1
  Pop $0
  ClearErrors
!macroend

!macro NSIS_HOOK_POSTINSTALL
  CreateDirectory "$WINDIR\SystemTemp"
  CreateDirectory "$WINDIR\System32\config\systemprofile\AppData\Local\Temp"
  CreateDirectory "$WINDIR\Installer"

  IfFileExists "$PROGRAMFILES32\WinFsp\bin\winfsp-x64.dll" infinitydisk_tauri_winfsp_ok 0
  IfFileExists "$PROGRAMFILES64\WinFsp\bin\winfsp-x64.dll" infinitydisk_tauri_winfsp_ok 0
  IfFileExists "$INSTDIR\vendor\winfsp.msi" 0 infinitydisk_tauri_winfsp_ok
    DetailPrint "Instalando o WinFsp (componente da unidade de disco)..."
    CopyFiles /SILENT "$INSTDIR\vendor\winfsp.msi" "$TEMP\infinitydisk-winfsp.msi"
    ExecWait '"$SYSDIR\msiexec.exe" /i "$TEMP\infinitydisk-winfsp.msi" /passive /norestart' $0
    DetailPrint "WinFsp: codigo $0"
  infinitydisk_tauri_winfsp_ok:
!macroend

!define INFINITY_SCRIPT "${__FILEDIR__}\stop-mount.ps1"
; Older versions can leave an orphaned WebDAV mount.
!macro NSIS_HOOK_PREINSTALL
  Push $0
  Push $1
  InitPluginsDir
  File "/oname=$PLUGINSDIR\stop-mount.ps1" "${INFINITY_SCRIPT}"
  infinitydisk_retry:
  StrCpy $0 "$SYSDIR"
  IfFileExists "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" 0 +2
  StrCpy $0 "$WINDIR\Sysnative"
  nsExec::ExecToStack /TIMEOUT=30000 '"$0\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "$PLUGINSDIR\stop-mount.ps1" -Vendor "$INSTDIR\vendor"'
  Pop $0
  Pop $1
  DetailPrint "InfinityDisk: $0 $1"
  Push $2
  ReadEnvStr $2 "INFINITY_INSTALL_TEST"
  StrCmp $2 "1" 0 +4
  FileOpen $2 "$TEMP\infinity-test.log" a
  FileWrite $2 "Exit=$0 $1"
  FileClose $2
  Pop $2
  StrCmp $0 0 infinitydisk_check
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

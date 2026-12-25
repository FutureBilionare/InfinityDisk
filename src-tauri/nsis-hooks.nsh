; Hook NSIS do instalador Tauri v2 (Windows).
; Garante diretorios temporarios do Windows Installer (corrige erro MSI 2203/1603 em KernelOS)
; e instala o WinFsp embutido se ainda nao estiver presente.
!macro NSIS_HOOK_PREINSTALL
  ; Keep a single helper. Probe without truncating the last working copy.
  infinitydisk_probe:
  IfFileExists "$INSTDIR\vendor\rclone.exe" 0 infinitydisk_ready
  SetFileAttributes "$INSTDIR\vendor\rclone.exe" NORMAL
  ClearErrors
  FileOpen $0 "$INSTDIR\vendor\rclone.exe" a
  IfErrors infinitydisk_busy
  FileClose $0
  Goto infinitydisk_ready
  infinitydisk_busy:
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Nao foi possivel gravar em $INSTDIR\vendor\rclone.exe. Desmonte a unidade, saia do InfinityDisk pela bandeja e tente novamente. Se persistir, reinicie o Windows e confira as permissoes da pasta." /SD IDCANCEL IDRETRY infinitydisk_probe
  Abort
  infinitydisk_ready:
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

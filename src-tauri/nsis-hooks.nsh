; Hook NSIS do instalador Tauri v2 (Windows).
; Garante diretorios temporarios do Windows Installer (corrige erro MSI 2203/1603 em KernelOS)
; e instala o WinFsp embutido se ainda nao estiver presente.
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

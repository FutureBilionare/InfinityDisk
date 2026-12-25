; Instala o WinFsp junto com o InfinityDisk (necessário para a unidade sem limite de tamanho).
; Só instala se ainda não existir. O Windows pede permissão de administrador para o WinFsp.
!macro customInstall
  IfFileExists "$PROGRAMFILES32\WinFsp\bin\winfsp-x64.dll" infinitydisk_winfsp_ok 0
  IfFileExists "$PROGRAMFILES64\WinFsp\bin\winfsp-x64.dll" infinitydisk_winfsp_ok 0
  IfFileExists "$INSTDIR\resources\vendor\winfsp.msi" 0 infinitydisk_winfsp_ok
    DetailPrint "Instalando o WinFsp (componente da unidade de disco)..."
    ExecWait '"$SYSDIR\msiexec.exe" /i "$INSTDIR\resources\vendor\winfsp.msi" /passive /norestart' $0
    DetailPrint "WinFsp: código $0"
  infinitydisk_winfsp_ok:
!macroend

; Garantir pastas temporarias do sistema (corrige erro MSI 2203 / 1603 em Windows customizado como KernelOS)
!macro customInstall
  CreateDirectory "$WINDIR\SystemTemp"
  CreateDirectory "$WINDIR\System32\config\systemprofile\AppData\Local\Temp"
  CreateDirectory "$WINDIR\Installer"
!macroend

param([Parameter(Mandatory)][string]$Vendor)
$ErrorActionPreference = 'Stop'
$vendorPath = [IO.Path]::GetFullPath($Vendor)
$processes = Get-CimInstance Win32_Process -Filter "Name LIKE 'rclone%.exe'"
foreach ($proc in $processes) {
    if (!$proc.ExecutablePath -or $proc.Name -notmatch '^rclone(-[0-9.]+)?\.exe$') { continue }
    $local = [IO.Path]::GetDirectoryName($proc.ExecutablePath) -eq $vendorPath
    $mount = $proc.CommandLine -match '\s+"?mount"?\s+"?:webdav:"?\s+"?[a-z]:"?\s+"?--webdav-url=http://127\.0\.0\.1:\d+/'
    if ($env:INFINITY_INSTALL_TEST) {
        Write-Output "PID=$($proc.ProcessId) local=$local mount=$mount"
    }
    if (!$local -or !$mount) { continue }
    $child = Get-Process -Id $proc.ProcessId -ErrorAction SilentlyContinue
    if (!$child) { continue }
    if ($child.Path -ne $proc.ExecutablePath) { throw 'Could not verify mount executable' }
    $child.Kill()
    if (!$child.WaitForExit(10000)) { throw 'Timeout waiting for mount to exit' }
}

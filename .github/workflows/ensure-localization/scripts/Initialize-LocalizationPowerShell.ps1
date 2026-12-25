# AWF's Linux chroot can expose a pseudo-filesystem as PowerShell's / drive.
# Use the real process directory and stock modules without changing the mounts.
if ($IsLinux -and (!$PWD -or $ExecutionContext.SessionState.Drive.GetAll().Where({ $_.Name -eq '/' }).Root -cne '/')) {
    foreach ($module in 'Microsoft.PowerShell.Management', 'Microsoft.PowerShell.Utility') {
        Import-Module -Name "$PSHOME/Modules/$module/$module.psd1" -ErrorAction Stop
    }
    Set-Location -LiteralPath "FileSystem::$([System.IO.Directory]::GetCurrentDirectory())" -ErrorAction Stop
}

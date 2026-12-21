# Lets this Windows PC run ARK maps for Jadro: Ubuntu on WSL2 with mirrored networking, a firewall
# opening for the map ports that only your Jadro server may use, WSL kept running, and then
# setup-wsl.sh inside Ubuntu. Run it in PowerShell as administrator, from the folder it came in:
#   powershell -ExecutionPolicy Bypass -File .\setup-pc.ps1 -Server TAILSCALE_ADDRESS -ServerLan HOME_ADDRESS
# Run it again after a restart Windows asks for; it carries on where it stopped.
#Requires -RunAsAdministrator
param(
    [Parameter(Mandatory)][string]$Server,
    [Parameter(Mandatory)][string]$ServerLan,
    [string]$Ports = "7841-7904"
)
$ErrorActionPreference = "Stop"
$distro = "Ubuntu-24.04"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

$build = [int](Get-CimInstance Win32_OperatingSystem).BuildNumber
if ($build -lt 22621) { throw "Mirrored networking needs Windows 11 22H2 or newer (this is build $build)." }

Write-Host "== WSL and Ubuntu"
# wsl.exe writes to the error stream when WSL is missing; that only means "not yet".
$ErrorActionPreference = "Continue"
$installed = (wsl.exe --list --quiet 2>&1 | Out-String) -replace "`0", "" -split "`r?`n" | Where-Object { $_.Trim() -eq $distro }
$ErrorActionPreference = "Stop"
if (-not $installed) {
    wsl.exe --install --distribution $distro --no-launch
    Write-Host "Ubuntu is being installed. If Windows asks to restart, restart and run this script again."
    Write-Host "Otherwise open Ubuntu once from the Start menu, create a user when it asks, close it, and run this script again."
    exit 0
}
wsl.exe --update | Out-Null

# Mirrored networking: WSL shares Windows' addresses, Tailscale included. WSL stays on while
# Windows runs, so the maps don't stop when no window is open.
$config = Join-Path $env:USERPROFILE ".wslconfig"
$memoryGb = [math]::Floor((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB * 0.75)
@"
[wsl2]
networkingMode=mirrored
memory=${memoryGb}GB
vmIdleTimeout=-1

[experimental]
hostAddressLoopback=true
"@ | Set-Content -Encoding ascii $config
Write-Host "WSL may use $memoryGb GB of memory and shares Windows' network."

Write-Host "== Firewall: map ports $Ports for your Jadro server only"
$wslVm = "{40E0AC32-46A5-438A-A0B2-2B479E8F2E90}"
# Rules from an earlier run stay: Windows can refuse to delete a Hyper-V rule. The ports and the
# server are part of the name, so other settings make new rules.
$rule = "JadroArkMaps-$Ports-$ServerLan"
if (Get-NetFirewallHyperVRule -Name $rule -ErrorAction SilentlyContinue) {
    Write-Host "The WSL rule is already there."
} else {
    New-NetFirewallHyperVRule -Name $rule -DisplayName "Jadro ARK maps" -Direction Inbound -VMCreatorId $wslVm `
        -Protocol UDP -LocalPorts $Ports -RemoteAddresses $ServerLan -Action Allow | Out-Null
}
if (Get-NetFirewallRule -Name $rule -ErrorAction SilentlyContinue) {
    Write-Host "The Windows rule is already there."
} else {
    New-NetFirewallRule -Name $rule -DisplayName "Jadro ARK maps" -Direction Inbound -Protocol UDP `
        -LocalPort $Ports -RemoteAddress $ServerLan -Action Allow -Profile Any | Out-Null
}

Write-Host "== Starting WSL with the new settings"
wsl.exe --shutdown
Start-Sleep -Seconds 3
$wslHere = (wsl.exe --distribution $distro --user root -- wslpath -a ($here -replace '\\', '/')).Trim()
wsl.exe --distribution $distro --user root -- env "JADRO_SERVER=$Server" bash "$wslHere/setup-wsl.sh"
if ($LASTEXITCODE -eq 3) {
    wsl.exe --shutdown
    Start-Sleep -Seconds 3
    wsl.exe --distribution $distro --user root -- env "JADRO_SERVER=$Server" bash "$wslHere/setup-wsl.sh"
}
if ($LASTEXITCODE -ne 0) { throw "The setup inside Ubuntu stopped (code $LASTEXITCODE); its last lines say why." }

Write-Host "== Starting WSL when you sign in to Windows"
$action = New-ScheduledTaskAction -Execute "wsl.exe" -Argument "--distribution $distro --user root --exec /bin/sleep infinity"
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -Hidden
Register-ScheduledTask -TaskName "Jadro WSL" -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName "Jadro WSL"

Write-Host ""
Write-Host "Done. In Jadro, open Game Servers > ARK Clusters: this PC is listed with Install ARK."
Write-Host "The PC hosts maps while it is on and you are signed in to Windows."

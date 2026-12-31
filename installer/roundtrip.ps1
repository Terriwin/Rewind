# Explicit opt-in local installation test. Only run with no existing Rewind installation.
[CmdletBinding()]
param([switch]$TestPath)
$ErrorActionPreference='Stop'
$root = Split-Path -Parent $PSScriptRoot
$code = '{47C43300-F2DC-4FB8-AEFA-23B3159BE0A2}'
$msi = Join-Path $root 'dist\Rewind-0.10.2-x64.msi'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$registry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Installer\UserData\$sid\Products\00334C74CD2F8BF4EAAF323B51B90E2A\InstallProperties"
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'Rewind.lnk'
$installer=New-Object -ComObject WindowsInstaller.Installer
if (@($installer.RelatedProducts('{0CC8DE02-761A-4164-9281-56A6F10B5E4D}')).Count -or
    (Test-Path $registry) -or (Test-Path $link) -or (Test-Path HKCU:\Software\Rewind) -or
    (Get-Process rewind -ErrorAction SilentlyContinue)) {throw 'Existing Rewind detected; skipping'}
$test = Join-Path $root ('target\install-'+[guid]::NewGuid().ToString('N'))
$dir = Join-Path $test 'Тест Rewind'
$exe = Join-Path $dir 'Rewind.exe'
function Read-UserPath { (Get-Item HKCU:\Environment).GetValue('Path',$null,'DoNotExpandEnvironmentNames') }
$before = Read-UserPath
if ($TestPath -and (!$before -or $before.Length -gt 1800)) {throw 'Use a disposable test account'}
function Invoke-Setup([string]$Arguments,[string]$Log) {
    $proc = Start-Process msiexec.exe -ArgumentList "$Arguments /qn /norestart /L*v ""$test\$Log.log""" -Wait -WindowStyle Hidden -PassThru
    if ($proc.ExitCode) {throw "MSI $($proc.ExitCode) in $test\$Log.log"}
}
New-Item -ItemType Directory -Path $test | Out-Null
$pathFlag = [int]$TestPath.IsPresent
Invoke-Setup "/i ""$msi"" APPDIR=""$dir"" ADD_TO_PATH=$pathFlag" 'setup'
try {
    if (!(Test-Path $exe) -or !(Test-Path "$dir\ffmpeg.exe")) {throw 'Custom directory failed'}
    if ((Get-ItemPropertyValue $registry DisplayName) -ne 'Rewind' -or
        !(Get-ItemPropertyValue $registry UninstallString)) {throw 'Missing uninstall registration'}
    if (!(Test-Path $link) -or (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath -ne $exe) {throw 'Bad shortcut'}
    $path = Read-UserPath
    if ($TestPath) {
        if ($path.TrimEnd('\') -cne "$($before.TrimEnd(';'));$dir") {throw 'Unexpected PATH append'}
    } elseif ($path -cne $before) {throw 'Unexpected PATH change'}
    Write-Host "Custom folder, registration, Start menu and PATH ($pathFlag) OK"
} finally {
    Invoke-Setup "/x $code" 'remove'
    # Windows Installer reuses a trailing delimiter and drops it on removal.
    if ($TestPath -and $before.EndsWith(';') -and (Read-UserPath) -ceq $before.TrimEnd(';')) {
        Set-ItemProperty HKCU:\Environment -Name Path -Value $before
    }
}
if ((Test-Path $link) -or (Test-Path $registry) -or (Test-Path $exe) -or (Test-Path "$dir\ffmpeg.exe") -or
    (Test-Path HKCU:\Software\Rewind) -or (Read-UserPath) -cne $before) {throw "Check cleanup in $test"}
Write-Host 'Uninstall OK'

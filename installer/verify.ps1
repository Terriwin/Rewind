# Verify MSI content without registering software in the user profile.
[CmdletBinding()]
param([string]$Package,[switch]$Preview)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (!$Package) {
    $version = [regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw),'(?m)^version\s*=\s*"([0-9.]+)"').Groups[1].Value
    $Package = Join-Path $root "dist\Rewind-$version-x64.msi"
}
$Package = (Get-Item -LiteralPath $Package).FullName
if ($Preview) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class RewindMsiPreview {
    [DllImport("msi.dll", CharSet=CharSet.Unicode)] static extern uint MsiOpenDatabaseW(string file, IntPtr mode, out uint db);
    [DllImport("msi.dll")] static extern uint MsiEnableUIPreview(uint db, out uint preview);
    [DllImport("msi.dll", CharSet=CharSet.Unicode)] static extern uint MsiPreviewDialogW(uint preview, string name);
    [DllImport("msi.dll")] static extern uint MsiCloseHandle(uint handle);
    static void Check(uint code) { if(code!=0) throw new Exception("MSI error "+code); }
    public static void CheckDialogs(string file){
        uint db=0,preview=0;
        try{
            Check(MsiOpenDatabaseW(file,IntPtr.Zero,out db));

            foreach(string name in new string[]{"Welcome","Progress","Done","Failed"}) {
                Check(MsiEnableUIPreview(db,out preview));
                Check(MsiPreviewDialogW(preview,name));
                Check(MsiCloseHandle(preview));preview=0;
            }
        }finally{
            if(preview!=0) MsiCloseHandle(preview);
            if(db!=0) MsiCloseHandle(db);
        }
    }
}
'@
    [RewindMsiPreview]::CheckDialogs($Package)
    Write-Host "MSI dialogs OK"
}
$out = Join-Path $root ('target\verify-'+[guid]::NewGuid().ToString('N').Substring(0,8))
$p = Start-Process -FilePath 'msiexec.exe' -WindowStyle Hidden -ArgumentList "/a ""$Package"" /qn /norestart TARGETDIR=""$out"" /L*v ""$out.log""" -PassThru -Wait
if ($p.ExitCode -ne 0) {throw "Administrative image failed ($($p.ExitCode)). See $out.log"}
$dir = Join-Path $out 'Programs\Rewind'
$items = @{RewindExe='Rewind.exe';FFmpegExe='ffmpeg.exe';Notice='NOTICE.txt';License='LICENSE.txt';Readme='README.md'}
foreach ($id in $items.Keys) {
    $actual = Get-FileHash -LiteralPath (Join-Path $dir $items[$id])
    $expected = Get-FileHash -LiteralPath (Join-Path $root "target\msi\$id")
    if ($actual.Hash -ne $expected.Hash){throw "Different payload in $id"}
}
Write-Host "All five files match the build"
# Restrict PATH to Windows, leaving only the package-local FFmpeg available.
$proc = Start-Process -FilePath (Join-Path $dir 'Rewind.exe') -ArgumentList '--self-test','--tray' -WorkingDirectory $out -WindowStyle Hidden -PassThru -Environment @{PATH="$env:SystemRoot\System32;$env:SystemRoot"}
if (!$proc.WaitForExit(15000) -or $proc.ExitCode -ne 0) {throw "Packaged self-test failed ($($proc.ExitCode))"}
Write-Host "Rewind synthetic self-test OK in $dir"


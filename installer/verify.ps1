# Verify MSI content without registering software in the user profile.
[CmdletBinding()]
param([string]$Package,[switch]$Preview)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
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

            foreach(string name in new string[]{"Welcome","Browse","Progress","Done","Failed"}) {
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
$items = @{RewindExe='Rewind.exe';FFmpegExe='ffmpeg.exe';Notice='NOTICE.txt';License='LICENSE.txt';Readme='FFmpeg.txt';Guide='START.txt'}
$zip = $Package -replace '-x64\.msi$','-win64-portable.zip'
$portable = Join-Path $out 'Проверка ZIP'
[IO.Compression.ZipFile]::ExtractToDirectory($zip,$portable)
foreach ($folder in @($dir,(Join-Path $portable 'Rewind'))) {
    if (@(Get-ChildItem -LiteralPath $folder -Force).Count -ne $items.Count) {throw "Unexpected files in $folder"}
    foreach ($id in $items.Keys) {
        $actual = Get-FileHash -LiteralPath (Join-Path $folder $items[$id])
        $reference = if ($folder -ne $dir -and $id -eq 'RewindExe') {'target\portable\rewind.exe'} else {"target\msi\$id"}
        $expected = Get-FileHash -LiteralPath (Join-Path $root $reference)
        if ($actual.Hash -ne $expected.Hash){throw "Different payload in $id"}
    }
    Write-Host "Payload verified in $folder"
    foreach ($mode in @('--self-test --tray','--check-encoders')) {
        $info = [Diagnostics.ProcessStartInfo]::new((Join-Path $folder 'Rewind.exe'),$mode)
        $info.WorkingDirectory = $out
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.WindowStyle = 'Hidden'
        $info.RedirectStandardOutput = $true
        $info.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
        $info.Environment['LOCALAPPDATA'] = $out
        $proc = [Diagnostics.Process]::Start($info)
        $output = $proc.StandardOutput.ReadToEndAsync()
        if (!$proc.WaitForExit(45000)) { $proc.Kill(); throw "$mode timed out" }
        Write-Host $output.Result
        if ($proc.ExitCode -ne 0) {throw "$mode failed ($($proc.ExitCode))"}
        Write-Host "$mode OK"
    }
}

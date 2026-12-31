param([int]$Seconds=305)
$ErrorActionPreference='Stop'
$app=@(Get-Process -Name rewind)
if ($app.Count -ne 1) {throw 'Expected one running Rewind'}
$children=Get-CimInstance Win32_Process -Filter "Name='ffmpeg.exe' AND ParentProcessId=$($app[0].Id)"
$streams=@{}
foreach ($child in $children) {
    if ($child.CommandLine -match 'ddagrab=output_idx=(\d+):framerate=(\d+)') {
        $streams[$Matches[1]]=Get-Process -Id $child.ProcessId
        Write-Host "Display $($Matches[1]) at $($Matches[2]) fps"
    }
}
if ($streams.Count -ne 2 -or !$streams['0'] -or !$streams['1']) {throw 'Expected two desktop encoders'}
$processes=@($app[0],$streams['0'],$streams['1'])
$file=Join-Path $PSScriptRoot '../target/running-dual.csv'
'sec,age,private_app,private_ff0,private_ff1,handles_app,handles_ff0,handles_ff1,rss_total,cpu_ms_app,cpu_ms_ff0,cpu_ms_ff1' | Set-Content $file -Encoding ascii
$clock=[Diagnostics.Stopwatch]::StartNew()
for ($i=0;$i -le $Seconds;$i+=5) {
    Start-Sleep -Milliseconds ([Math]::Max(0, [int]($i*1000-$clock.ElapsedMilliseconds)))
    foreach ($p in $processes) {
        $p.Refresh()
        if ($p.HasExited) {throw 'Recording process exited'}
    }
    $line=@([int]$clock.Elapsed.TotalSeconds,[int]((Get-Date)-$app[0].StartTime).TotalSeconds)
    $line+=$processes.PrivateMemorySize64
    $line+=$processes.HandleCount
    $line+=($processes.WorkingSet64 | Measure-Object -Sum).Sum
    foreach ($p in $processes) { $line += [long]$p.TotalProcessorTime.TotalMilliseconds }
    $line -join ',' | Add-Content $file -Encoding ascii
}
Get-Content $file -Tail 1

# Windows x64, Windows PowerShell 5.1 or newer. Uses only components built into Windows.
# Saved with a byte order mark, so 5.1 reads the Russian texts correctly.
[CmdletBinding()]
param([string]$FFmpeg=(Get-Command ffmpeg.exe -ErrorAction Stop).Source,[switch]$ReuseCab)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
function Publish-File([string]$From,[string]$To) {
    if (Test-Path -LiteralPath $To) {Remove-Item -LiteralPath $To -Force}
    [IO.File]::Move($From,$To)
}
$root = Split-Path -Parent $PSScriptRoot
$stage = Join-Path $root 'target\msi'
$release = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $stage,$release | Out-Null
$version = [regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw),'(?m)^version\s*=\s*"([0-9.]+)"').Groups[1].Value
if (-not $version) {throw 'Missing package version'}
$package = Join-Path $release "Rewind-$version-x64.msi"
if ((Get-FileHash -LiteralPath $FFmpeg).Hash -ne '3AB4A9C404504EBFF6662D6A48661DB952F88EE7FB7D5949A711CAD7A763B2CF') {
    throw 'Expected FFmpeg 9.1 full Gyan x64. Review hash, licensing and codec support before updating.'
}
$files = [ordered]@{
    RewindExe = @('Rewind.exe',(Join-Path $root 'target\release\rewind.exe'))
    FFmpegExe = @('ffmpeg.exe',$FFmpeg)
    License = @('LICENSE.txt',(Join-Path (Split-Path (Split-Path $FFmpeg)) 'LICENSE'))
    Readme = @('FFmpeg.txt',(Join-Path (Split-Path (Split-Path $FFmpeg)) 'README.txt'))
    Guide = @('START.txt',(Join-Path $PSScriptRoot 'START.txt'))
    Notice = @('NOTICE.txt',(Join-Path $PSScriptRoot 'NOTICE.txt'))
}
$archive = Join-Path $stage 'payload.cab'
if (!$ReuseCab) {
    # Panic messages contain source paths. Keep the name of the Windows user out of them.
    # This variable replaces the flags of .cargo/config.toml, so the static runtime is repeated.
    $flags = @('-Ctarget-feature=+crt-static')
    foreach ($pair in @(@($env:USERPROFILE,'~'),@($root,'rewind'))) {$flags += "--remap-path-prefix=$($pair[0])=$($pair[1])"}
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
    Push-Location $root
    try {
        cargo build --release --locked --offline
        if ($LASTEXITCODE) {throw 'Release build failed'}
        cargo build --profile portable --features portable --locked --offline
        if ($LASTEXITCODE) {throw 'Portable build failed'}
        foreach ($exe in 'target\release\rewind.exe','target\portable\rewind.exe') {
            $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Join-Path $root $exe)))
            if ($text.IndexOf($env:USERPROFILE,[StringComparison]::OrdinalIgnoreCase) -ge 0) {throw "User path left in $exe"}
        }
    } finally {Pop-Location; Remove-Item Env:CARGO_ENCODED_RUSTFLAGS}
    if (!((& $FFmpeg -hide_banner -encoders 2>$null) -match 'h264_nvenc')) {throw 'FFmpeg needs h264_nvenc'}
    if (!((& $FFmpeg -hide_banner -filters 2>$null) -match 'ddagrab')) {throw 'FFmpeg needs ddagrab'}
    $ddf = @('.OPTION EXPLICIT','.Set CabinetNameTemplate=payload.cab','.Set DiskDirectoryTemplate=.','.Set MaxDiskSize=0','.Set MaxCabinetSize=0','.Set Cabinet=on','.Set Compress=on','.Set CompressionType=MSZIP')
    foreach($key in $files.Keys) {
        $path = $files[$key][1]
        if (!(Test-Path -LiteralPath $path -PathType Leaf)){throw "Missing file $path"}
        Copy-Item -LiteralPath $path -Destination (Join-Path $stage $key) -Force
        $ddf += "$key $key"
    }
    Push-Location $stage
    try {
        $ddf | Set-Content payload.ddf -Encoding ascii
        makecab.exe /V1 /F payload.ddf > makecab.log
        if ($LASTEXITCODE -or !(Test-Path -LiteralPath $archive)) {throw 'Cabinet build failed'}
    } finally { Pop-Location }
} else {
    foreach ($key in $files.Keys) {
        if ((Get-FileHash (Join-Path $stage $key)).Hash -ne (Get-FileHash $files[$key][1]).Hash) {throw 'Stale package staging, rebuild without -ReuseCab'}
    }
}
Write-Host "Embedded cabinet $((Get-Item $archive).Length) bytes"

# Build a per-user, compressed x64 MSI. IDT imports use the package code page.
function Invoke-MsiMethod($Object,[string]$Name,[object[]]$Params=@()) {
    for($i=0;$i -lt $Params.Count;$i++){ $Params[$i]=$Params[$i].PSObject.BaseObject }
    $Object.GetType().InvokeMember($Name,'InvokeMethod',$null,$Object,$Params)
}
function Set-MsiProperty($Object,[string]$Name,[object[]]$Params) {
    for($i=0;$i -lt $Params.Count;$i++){ $Params[$i]=$Params[$i].PSObject.BaseObject }
    $Object.GetType().InvokeMember($Name,'SetProperty',$null,$Object,$Params)
}
function Add-MsiTable([string]$Name,[string]$Columns,[string]$Keys,[string[]]$Rows) {
    $fields=$Columns.Split(' ')
    $lines=@(
        (($fields | ForEach-Object {$_.Split(':')[0]}) -join [char]9)
        (($fields | ForEach-Object {$_.Split(':')[1]}) -join [char]9)
        (($Name+' '+$Keys).Replace(' ',"`t"))
    )
    foreach($row in $Rows){
        $cells=$row.Split('~')
        if($cells.Count -ne $fields.Count){throw "$Name columns incorrect in $row"}
        $lines+=($cells -join [char]9).Replace('@@','~')
    }
    [IO.File]::WriteAllLines((Join-Path $stage "$Name.idt"),[string[]]$lines,[Text.Encoding]::GetEncoding(1251))
    try {Invoke-MsiMethod $db Import @($stage,"$Name.idt")}catch{throw "$Name import failed. $_"}
}
$installer=New-Object -ComObject WindowsInstaller.Installer
$draft=Join-Path $stage ('package-'+[guid]::NewGuid().ToString()+'.msi')
$db=Invoke-MsiMethod $installer OpenDatabase @($draft,3)
[IO.File]::WriteAllLines((Join-Path $stage 'encoding.idt'),[string[]]@('','','1251	_ForceCodepage'),[Text.Encoding]::ASCII)
Invoke-MsiMethod $db Import @($stage,'encoding.idt')
$summary=$db.GetType().InvokeMember('SummaryInformation','GetProperty',$null,$db,@(15))
$packageId=[guid]::NewGuid().ToString('B').ToUpperInvariant()
foreach ($item in @(@(1,[int16]1251),@(2,'Installation Database'),@(3,'Rewind'),@(4,'Rewind'),@(7,'x64;1049'),@(9,$packageId),@(14,500),@(15,10),@(18,'Rewind build tools'),@(19,2))) {
    Set-MsiProperty $summary 'Property' $item
}
Invoke-MsiMethod $summary Persist
# Keep the upgrade code and component IDs across releases. Allocate a product ID per version.
$upgrade='{0CC8DE02-761A-4164-9281-56A6F10B5E4D}'
$product = switch ($version) {
    '0.13.1' {'{FFE758EC-60B6-4B2A-BD03-2A665B746BE1}'}
    '0.13.0' {'{558573F9-65FC-4D84-A66D-2B27D0CA084F}'}
    '0.12.2' {'{13B01ADD-826E-457E-8D3E-EEE69888AE57}'}
    '0.12.1' {'{1CAE064F-DB98-4ED0-9DC2-718618EEB7BD}'}
    '0.12.0' {'{0384B099-264D-41B5-B4F9-C1871179C263}'}
    '0.11.1' {'{D0FDE8EB-A4C5-40A4-A1D3-7BEAE104CBA5}'}
    '0.11.0' {'{448E5585-82BE-488D-9855-8B728190EFA8}'}
    '0.10.2' {'{47C43300-F2DC-4FB8-AEFA-23B3159BE0A2}'}
    '0.6.0' {'{18533143-F45C-48F2-8432-2272CE67A906}'}
    default {throw 'Allocate a new MSI ProductCode for this version'}
}
Add-MsiTable Property 'Property:s72 Value:l0' Property @(
    "ProductCode~$product","UpgradeCode~$upgrade",'ProductName~Rewind',"ProductVersion~$version",
    'ProductLanguage~1049','Manufacturer~Rewind','ARPNOMODIFY~1','ARPNOREPAIR~1',
    'ARPPRODUCTICON~rewind.ico','SecureCustomProperties~OLDERREWIND;NEWERREWIND;APPDIR;ADD_TO_PATH','DefaultUIFont~Normal'
)
# The icon of the entry in installed programs. Streams are imported from a folder named after the table.
$icons=Join-Path $stage 'Icon'
New-Item -ItemType Directory -Force $icons | Out-Null
$draw=Start-Process -FilePath $files['RewindExe'][1] -ArgumentList "--write-icon `"$icons\rewind.ico`"" -Wait -PassThru
if ($draw.ExitCode) {throw 'Icon was not written'}
Add-MsiTable Icon 'Name:s72 Data:v0' Name @('rewind.ico~rewind.ico')
Add-MsiTable Directory 'Directory:s72 Directory_Parent:S72 DefaultDir:l255' Directory @(
    'TARGETDIR~~SourceDir','LocalAppDataFolder~TARGETDIR~.','Programs~LocalAppDataFolder~Programs',
    'APPDIR~Programs~Rewind','ProgramMenuFolder~TARGETDIR~.'
)
Add-MsiTable Feature 'Feature:s38 Feature_Parent:S38 Title:L64 Description:L255 Display:I2 Level:i2 Directory_:S72 Attributes:i2' Feature @('Main~~Rewind~~1~1~APPDIR~0')
Add-MsiTable Component 'Component:s72 ComponentId:S38 Directory_:s72 Attributes:i2 Condition:S255 KeyPath:S72' Component @(
    'App~{C4D71CD2-69AE-4318-8ABB-9792AC5E974A}~APPDIR~256~~RewindExe',
    'Codec~{F58C95E4-51A5-49D8-8BB5-60A008D37E18}~APPDIR~256~~FFmpegExe',
    'UserPath~{535A72B5-FF4A-4C5A-ACD6-464D41C45951}~APPDIR~260~ADD_TO_PATH=1~PathFlag',
    'Menu~{63C65FF4-9575-4A69-A113-33C343D6C8F6}~APPDIR~260~~InstalledPath'
)
Add-MsiTable FeatureComponents 'Feature_:s38 Component_:s72' 'Feature_ Component_' @('Main~App','Main~Codec','Main~Menu','Main~UserPath')
Add-MsiTable Registry 'Registry:s72 Root:i2 Key:l255 Name:L255 Value:L0 Component_:s72' Registry @('PathFlag~1~Software\Rewind~UserPath~[APPDIR]~UserPath','InstalledPath~1~Software\Rewind~InstallPath~[APPDIR]~Menu')
# @@ encodes the literal tilde in the IDT row delimiter format.
Add-MsiTable Environment 'Environment:s72 Name:l255 Value:L0 Component_:s72' Environment @('UserBin~=-Path~[@@];[APPDIR]~UserPath')
Add-MsiTable CheckBox 'Property:s72 Value:L64' Property @('ADD_TO_PATH~1')
Add-MsiTable Shortcut 'Shortcut:s72 Directory_:s72 Name:l128 Component_:s72 Target:s72 Arguments:S255 Description:L255 Hotkey:I2 Icon_:S72 IconIndex:I2 ShowCmd:I2 WkDir:S72' Shortcut @(
    'RewindMenu~ProgramMenuFolder~Rewind~Menu~[#RewindExe]~~Rewind~~~~1~APPDIR'
)
$entries=@()
$seq=0
foreach ($key in $files.Keys) {
    $seq++
    $bytes=(Get-Item (Join-Path $stage $key)).Length
    $component=if($key -eq 'FFmpegExe'){'Codec'}else{'App'}
    $entries+="$key~$component~$($files[$key][0])~$bytes~~~512~$seq"
}
Add-MsiTable File 'File:s72 Component_:s72 FileName:l255 FileSize:i4 Version:S72 Language:S20 Attributes:I2 Sequence:i2' File $entries
Add-MsiTable Media 'DiskId:i2 LastSequence:i2 DiskPrompt:L64 Cabinet:S255 VolumeLabel:S32 Source:S72' DiskId @("1~$seq~~#payload.cab~~")
Add-MsiTable Upgrade 'UpgradeCode:s38 VersionMin:S20 VersionMax:S20 Language:S255 Attributes:i4 Remove:S255 ActionProperty:s72' 'UpgradeCode VersionMin VersionMax Language Attributes' @(
    "$upgrade~0.0.0~$version~~256~~OLDERREWIND","$upgrade~$version~~~2~~NEWERREWIND"
)
Add-MsiTable LaunchCondition 'Condition:s255 Description:l255' Condition @(
    'VersionNT64~Требуется 64-разрядная Windows.',
    'NOT NEWERREWIND OR Installed~Уже установлена более новая версия Rewind.'
)
$common=@('FindRelatedProducts~~25','LaunchConditions~~100','ValidateProductID~~700','CostInitialize~~800','FileCost~~900','CostFinalize~~1000')
Add-MsiTable InstallExecuteSequence 'Action:s72 Condition:S255 Sequence:I2' Action ($common+@(
    'InstallValidate~~1400','InstallInitialize~~1500','RemoveExistingProducts~OLDERREWIND~1501',
    'ProcessComponents~~1600','UnpublishFeatures~~1800','RemoveRegistryValues~~2600',
    'RemoveEnvironmentStrings~~3300','RemoveShortcuts~~3200','ForgetStartup~REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE~3400','RemoveFiles~~3500','RemoveFolders~~3600','CreateFolders~~3700',
    'InstallFiles~~4000','CreateShortcuts~~4500','WriteRegistryValues~~5000',
    'WriteEnvironmentStrings~~5200','RegisterUser~~6000','RegisterProduct~~6100','PublishFeatures~~6300','PublishProduct~~6400','InstallFinalize~~6600'
))
# Removes the sign-in entry of this copy on uninstall, never during an update. Failure is ignored.
Add-MsiTable CustomAction 'Action:s72 Type:i2 Source:S72 Target:S255' Action @('ForgetStartup~1106~RewindExe~--disable-startup')
Add-MsiTable AdminExecuteSequence 'Action:s72 Condition:S255 Sequence:I2' Action @(
    'CostInitialize~~800','FileCost~~900','CostFinalize~~1000','InstallValidate~~1400','InstallInitialize~~1500','InstallAdminPackage~~3900','InstallFiles~~4000','InstallFinalize~~6600'
)
Add-MsiTable AdminUISequence 'Action:s72 Condition:S255 Sequence:I2' Action @('CostInitialize~~800','FileCost~~900','CostFinalize~~1000','ExecuteAction~~1300')

# All controls are native MSI controls. No Run entry at setup.
Add-MsiTable TextStyle 'TextStyle:s72 FaceName:s32 Size:i2 Color:I4 StyleBits:I2' TextStyle @(
    'Normal~Segoe UI~9~3289650~0','Title~Segoe UI~16~1513239~1','Lead~Segoe UI~10~2368548~1'
)
Add-MsiTable Dialog 'Dialog:s72 HCentering:i2 VCentering:i2 Width:i2 Height:i2 Attributes:i4 Title:L128 Control_First:s50 Control_Default:S50 Control_Cancel:S50' Dialog @(
    'Welcome~50~50~370~152~3~Rewind [ProductVersion]~Install~Install~Cancel',
    'Browse~50~50~370~239~3~Папка для Rewind~Drives~OK~Back',
    'Progress~50~50~370~93~1~Rewind [ProductVersion]~Heading~~',
    'Done~50~50~370~120~3~Rewind [ProductVersion]~Close~Close~Close',
    'Failed~50~50~370~120~3~Rewind [ProductVersion]~Close~Close~Close'
)
$controls = @(
    'Welcome~Heading~Text~18~14~330~26~3~~{\Title}Установка Rewind~~',
    'Welcome~Label~Text~19~50~330~12~3~~Папка~~',
    'Welcome~Folder~PathEdit~19~64~250~18~3~APPDIR~~Choose~',
    'Welcome~Choose~PushButton~275~63~76~20~3~~Обзор…~Install~',
    'Welcome~Rule~Line~0~108~370~1~1~~~~',
    'Welcome~Install~PushButton~180~119~92~21~3~~Установить~Cancel~',
    'Welcome~Cancel~PushButton~278~119~74~21~3~~Отмена~Folder~',
    'Browse~Drives~DirectoryCombo~15~12~236~80~393219~APPDIR~~Up~',
    'Browse~Up~PushButton~255~11~46~20~3~~Вверх~Create~',
    'Browse~Create~PushButton~304~11~54~20~3~~Создать~Folders~',
    'Browse~Folders~DirectoryList~15~36~342~126~3~APPDIR~~Entry~',
    'Browse~Entry~PathEdit~15~169~342~18~3~APPDIR~~OK~',
    'Browse~OK~PushButton~190~203~80~21~3~~Выбрать~Back~',
    'Browse~Back~PushButton~277~203~80~21~3~~Отмена~Drives~',
    'Progress~Heading~Text~18~13~335~23~3~~{\Lead}Настройка Rewind~~',
    'Progress~Bar~ProgressBar~19~43~332~12~1~~~~',
    'Done~Heading~Text~18~14~330~26~3~~{\Title}Готово~~',
    'Done~Body~Text~19~46~333~16~3~~Панель открывается по Alt + \.~~',
    'Done~Close~PushButton~277~86~75~22~3~~Закрыть~Close~',
    'Failed~Heading~Text~18~14~330~26~3~~{\Title}Не удалось установить~~',
    'Failed~Body~Text~19~46~333~16~3~~Закройте Rewind и попробуйте ещё раз.~~',
    'Failed~Close~PushButton~277~86~75~22~3~~Закрыть~Close~'
)
Add-MsiTable Control 'Dialog_:s72 Control:s50 Type:s20 X:i2 Y:i2 Width:i2 Height:i2 Attributes:I4 Property:S50 Text:L0 Control_Next:S50 Help:L50' 'Dialog_ Control' $controls
Add-MsiTable ControlEvent 'Dialog_:s72 Control_:s50 Event:s50 Argument:s255 Condition:S255 Ordering:I2' 'Dialog_ Control_ Event Argument Condition' @(
    'Welcome~Choose~[PREV_DIR]~[APPDIR]~1~1','Welcome~Choose~SpawnDialog~Browse~1~2',
    'Browse~Up~DirectoryListUp~0~1~1','Browse~Create~DirectoryListNew~0~1~1',
    'Browse~OK~SetTargetPath~APPDIR~1~1','Browse~OK~EndDialog~Return~1~2',
    'Browse~Back~[APPDIR]~[PREV_DIR]~1~1','Browse~Back~EndDialog~Return~1~2',
    'Welcome~Install~SetTargetPath~APPDIR~1~1','Welcome~Install~EndDialog~Return~1~2','Welcome~Cancel~EndDialog~Exit~1~1',
    'Done~Close~EndDialog~Return~1~1','Failed~Close~EndDialog~Return~1~1'
)
Add-MsiTable EventMapping 'Dialog_:s72 Control_:s50 Event:s50 Attribute:s50' 'Dialog_ Control_ Event' @('Progress~Bar~SetProgress~Progress')
Add-MsiTable InstallUISequence 'Action:s72 Condition:S255 Sequence:I2' Action ($common + @(
    'Welcome~NOT Installed~1230','Progress~~1280','ExecuteAction~~1300','Done~NOT REMOVE~-1','Failed~~-3'
))

$view=Invoke-MsiMethod $db OpenView @('INSERT INTO _Streams (Name, Data) VALUES (?, ?)')
$record=Invoke-MsiMethod $installer CreateRecord @(2)
Set-MsiProperty $record StringData @(1,'payload.cab')
Invoke-MsiMethod $record SetStream @(2,$archive)
Invoke-MsiMethod $view Execute @($record)
Invoke-MsiMethod $view Close
Invoke-MsiMethod $db Commit
foreach ($obj in @($record,$view,$summary,$db,$installer)){[void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($obj)}
Publish-File $draft $package
Write-Host "Built $package"



# A fresh allowlist prevents accidental publication of local settings and recordings.
$zip = Join-Path $release "Rewind-$version-win64-portable.zip"
$portable = Join-Path $stage ("zip-"+[guid]::NewGuid().ToString('N')+"\Rewind")
New-Item -ItemType Directory -Path $portable | Out-Null
foreach ($key in $files.Keys) {
    $source = if ($key -eq 'RewindExe') {Join-Path $root 'target\portable\rewind.exe'} else {$files[$key][1]}
    Copy-Item -LiteralPath $source -Destination (Join-Path $portable $files[$key][0])
}
[IO.Compression.ZipFile]::CreateFromDirectory($portable,"$portable.zip",[IO.Compression.CompressionLevel]::Optimal,$true)
Publish-File "$portable.zip" $zip
Write-Host "Built $zip"

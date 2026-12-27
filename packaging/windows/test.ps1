# Tries the installer in target/dist: installs it, installs it again over the
# running app, and removes it. Meant for CI. Outputs the product code.
$ErrorActionPreference = 'Stop'
$root = Resolve-Path "$PSScriptRoot/../.."
$names = @{}
Get-Content "$root/packaging/app.env" | Where-Object { $_ -match '^([A-Z_]+)="?(.*?)"?$' } |
  ForEach-Object { $names[$Matches[1]] = $Matches[2] }
$name = $names.APP_NAME
$bin = $names.APP_BIN
$msi = (Get-Item "$root/target/dist/*.msi").FullName
$exe = "$env:LOCALAPPDATA\Programs\$name\$bin.exe"
$cli = "$($names.CLI_BIN).exe"
$shortcut = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\$name.lnk"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

function Assert($condition, $message) {
  if (-not $condition) { throw "Failed: $message" }
  Write-Output "OK: $message"
}

function Installer($what, $package) {
  $log = "$env:TEMP\msi.log"
  $process = Start-Process msiexec -ArgumentList "$what `"$package`" /qn /norestart /l*v `"$log`"" -Wait -PassThru
  if ($process.ExitCode -ne 0) {
    Get-Content $log | Select-Object -Last 150
    throw "msiexec $what ended with $($process.ExitCode)"
  }
}

# The folders in the user's PATH.
function UserPath { [Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ } }

# How often the program's folder is among them.
function PathEntries { @(UserPath | Where-Object { $_.TrimEnd('\') -eq (Split-Path $exe) }).Count }

function NewCode { [guid]::NewGuid().ToString('B').ToUpper() }

# Closes the files these objects have open.
function Release($objects) {
  foreach ($object in $objects) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($object) }
}

$windowsInstaller = New-Object -ComObject WindowsInstaller.Installer

# The product codes of the installed versions.
function Installed {
  $windowsInstaller.RelatedProducts("{$($names.MSI_UPGRADE_CODE)}") | ForEach-Object { $_ }
}

$path = @(UserPath) -join ';'
Installer '/i' $msi
Assert (Test-Path $exe) "$exe is there"
Assert (Test-Path "$(Split-Path $exe)\THIRD-PARTY-LICENSES.txt") 'the licences are there'
Assert (Test-Path $shortcut) 'the Start menu has it'
Assert (@(Installed).Count -eq 1) 'Windows knows of one version'
$code = @(Installed)[0]
"product-code=$code" >> $env:GITHUB_OUTPUT
Assert ($windowsInstaller.ProductInfo($code, 'AssignmentType') -eq '0') 'it is installed for this user only'
$info = (Get-Item $exe).VersionInfo
Assert ($info.ProductName -eq $name) "the program says it is $($info.ProductName) $($info.FileVersion)"
Assert (-not (Get-Process $bin -ErrorAction SilentlyContinue)) 'a silent install does not start it'

Assert ((PathEntries) -eq 1) 'its folder is in the PATH'
# As a terminal opened now has it.
$env:Path += ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
$version = & $cli --version
Assert ($version -like "$($names.CLI_BIN) *") "a terminal finds $version"
& $cli full --output "$env:TEMP\shot.png"
Assert ($LASTEXITCODE -eq 0 -and (Test-Path "$env:TEMP\shot.png")) 'it takes a screenshot'

$app = Start-Process $exe -PassThru
Start-Sleep 15
Assert (-not $app.HasExited) 'it starts and keeps running'
$log = "$env:LOCALAPPDATA\$name\data\logs\$bin.log"
Assert ((Test-Path $log) -and (Select-String ' starting ' $log -Quiet)) 'it writes a log'

# As an upgrade does: another product code, over the running app. The app is
# started from the login item afterwards, which must survive that.
if (-not (Test-Path $run)) { New-Item $run -Force | Out-Null }
Set-ItemProperty $run $name "`"$exe`" --hidden"
$other = "$env:TEMP\upgrade.msi"
Copy-Item $msi $other
$database = $windowsInstaller.OpenDatabase($other, 1)
$view = $database.OpenView("UPDATE ``Property`` SET ``Value`` = '$(NewCode)' WHERE ``Property`` = 'ProductCode'")
$view.Execute()
$view.Close()
$database.Commit()
Release $view, $database
# The package code, which has to differ too.
$summary = $windowsInstaller.SummaryInformation($other, 1)
[void][__ComObject].InvokeMember('Property', 'SetProperty', $null, $summary, @(9, (NewCode)))
$summary.Persist()
Release $summary

Installer '/i' $other
Assert $app.HasExited 'an upgrade has the running app quit'
Assert (Test-Path $exe) 'the program is there after the upgrade'
Assert (@(Installed).Count -eq 1) 'the old version is gone'
Assert ((PathEntries) -eq 1) 'its folder is in the PATH once after the upgrade'
Assert ($null -ne (Get-ItemProperty $run).$name) 'it still starts at login after the upgrade'

$app = Start-Process $exe -PassThru
Start-Sleep 10
Installer '/x' $other
Assert $app.HasExited 'removing it has the running app quit'
Assert (-not (Test-Path (Split-Path $exe))) 'its folder is gone'
Assert (-not (Test-Path $shortcut)) 'the Start menu entry is gone'
$left = @(UserPath) -join ';'
Assert ($left -eq $path) "the PATH is '$left', as it was ('$path')"
Assert (@(Installed).Count -eq 0) 'Windows no longer knows of it'
Assert ($null -eq (Get-ItemProperty $run).$name) 'it no longer starts at login'

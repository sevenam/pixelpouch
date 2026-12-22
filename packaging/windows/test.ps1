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

function Installed {
  @(Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' |
    Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq $name })
}

Installer '/i' $msi
Assert (Test-Path $exe) "$exe is there"
Assert (Test-Path $shortcut) 'the Start menu has it'
Assert ((Installed).Count -eq 1) 'Settings lists it once'
"product-code=$((Installed)[0].PSChildName)" >> $env:GITHUB_OUTPUT
$info = (Get-Item $exe).VersionInfo
Assert ($info.ProductName -eq $name) "the program says it is $($info.ProductName) $($info.FileVersion)"
Assert (-not (Get-Process $bin -ErrorAction SilentlyContinue)) 'a silent install does not start it'

$app = Start-Process $exe -PassThru
Start-Sleep 15
Assert (-not $app.HasExited) 'it starts and keeps running'

# As an upgrade does: another product code, over the running app. The app is
# started from the login item afterwards, which must survive that.
Set-ItemProperty $run $name "`"$exe`" --hidden"
$other = "$env:TEMP\upgrade.msi"
Copy-Item $msi $other
$windowsInstaller = New-Object -ComObject WindowsInstaller.Installer
$database = $windowsInstaller.OpenDatabase($other, 1)
foreach ($sql in "UPDATE ``Property`` SET ``Value`` = '{$([guid]::NewGuid().ToString().ToUpper())}' WHERE ``Property`` = 'ProductCode'") {
  $view = $database.OpenView($sql)
  $view.Execute()
  $view.Close()
}
$database.Commit()
$summary = $windowsInstaller.SummaryInformation($other, 1)
$summary.Property(9) = "{$([guid]::NewGuid().ToString().ToUpper())}"
$summary.Persist()
foreach ($com in $view, $summary, $database, $windowsInstaller) {
  [void][Runtime.InteropServices.Marshal]::ReleaseComObject($com)
}
[GC]::Collect()
[GC]::WaitForPendingFinalizers()

Installer '/i' $other
Assert $app.HasExited 'an upgrade has the running app quit'
Assert (Test-Path $exe) 'the program is there after the upgrade'
Assert ((Installed).Count -eq 1) 'Settings still lists it once'
Assert ($null -ne (Get-ItemProperty $run).$name) 'it still starts at login after the upgrade'

$app = Start-Process $exe -PassThru
Start-Sleep 10
Installer '/x' $other
Assert $app.HasExited 'removing it has the running app quit'
Assert (-not (Test-Path (Split-Path $exe))) 'its folder is gone'
Assert (-not (Test-Path $shortcut)) 'the Start menu entry is gone'
Assert ((Installed).Count -eq 0) 'Settings no longer lists it'
Assert ($null -eq (Get-ItemProperty $run).$name) 'it no longer starts at login'

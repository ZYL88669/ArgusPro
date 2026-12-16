# Offline contract tests. The adapter below is evaluated only after all network cmdlet names
# have been replaced with names of explicit memory-only fakes. Requires no elevation.
$ErrorActionPreference = 'Stop'
$source = Get-Content (Join-Path $PSScriptRoot '..\src-gpui\src\routes.ps1') -Encoding utf8 -Raw
$source = $source -replace '(?m)^Import-Module .+$','' -replace '(?m)^exit 0\s*$','return'
$source = $source.Replace('Get-NetIPAddress','Read-TestCard').Replace('Get-NetRoute','Read-TestRow').Replace('New-NetRoute','Add-TestRow').Replace('Remove-NetRoute','Remove-TestRow')
if ($source -match '(?i)\b[a-z]+-Net\w+' -or $source -match 'Import-Module') {throw 'Unmocked network operation'}
$code = [scriptblock]::Create($source)
$stores = @{ActiveStore=@();PersistentStore=@()}
$nic = [pscustomobject]@{IPAddress='192.0.2.8';InterfaceAlias='Example';InterfaceIndex=7;AddressState='Preferred';PrefixLength=24}
function Read-TestCard { $nic }
function Read-TestRow($PolicyStore) { $stores[$PolicyStore] }
function Add-TestRow($DestinationPrefix,$InterfaceIndex,$NextHop,$RouteMetric,$PolicyStore) {
    if ($RouteMetric -eq 13) {throw 'Simulated failure'}
    $row = [pscustomobject]@{AddressFamily='IPv4';DestinationPrefix=$DestinationPrefix;InterfaceIndex=$InterfaceIndex;InterfaceAlias='Example';NextHop=$NextHop;RouteMetric=$RouteMetric;Protocol=3}
    $stores.ActiveStore += $row
    if (!$PolicyStore) { $stores.PersistentStore += $row }
}
function Remove-TestRow($InputObject) {
    foreach ($name in @('ActiveStore','PersistentStore')) {
        $stores[$name] = @($stores[$name] | Where-Object { $_ -ne $InputObject })
    }
}
function Invoke-Example($before,$after,$same=$false) {
    $change=@{before=$before;after=$after;same_key=$same;card=@{name='Example';index=7;ip='192.0.2.8';prefix=24}}
    & $code
}
function Assert-Counts($live,$disk) {
    if ($stores.ActiveStore.Count -ne $live -or $stores.PersistentStore.Count -ne $disk) {throw 'Wrong active or persistent route count'}
}
function Assert-Rejected([scriptblock]$Attempt) {
    try {& $Attempt} catch {return}
    throw 'An invalid change succeeded'
}
$r=@{dest='198.51.100.0/24';index=7;gateway='192.0.2.2';alias='Example';metric=1;keep=$true}
Invoke-Example $null $r
Assert-Counts 1 1
Assert-Rejected {Invoke-Example $null $r}
$bad=$r.Clone();$bad.metric=12
Assert-Rejected {Invoke-Example $bad $null}
$bad.metric=13
Assert-Rejected {Invoke-Example $r $bad $true}
Assert-Counts 1 1
if ($stores.ActiveStore[0].RouteMetric -ne 1) {throw 'Failed to restore original'}
$tmp=$r.Clone();$tmp.keep=$false;$tmp.metric=3
Invoke-Example $r $tmp $true
Assert-Counts 1 0
$next=$tmp.Clone();$next.dest='203.0.113.5/32'
Invoke-Example $tmp $next
Assert-Counts 1 0
Invoke-Example $next $null
Assert-Counts 0 0
'PASS: add, duplicate, stale, rollback, lifetime, replace, delete'

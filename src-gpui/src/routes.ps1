# ArgusPro. No expression evaluation or command text is accepted from the UI.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Import-Module "$PSHOME\Modules\NetTCPIP\NetTCPIP.psd1" -ErrorAction Stop
function Read-RouteSnapshot {
    $cards = @(Get-NetIPAddress -AddressFamily IPv4 | Where-Object {
        $_.AddressState -eq 'Preferred' -and $_.IPAddress -notlike '127.*'
    } | ForEach-Object {
        [ordered]@{ index=[int]$_.InterfaceIndex; name=$_.InterfaceAlias; ip=$_.IPAddress; prefix=[int]$_.PrefixLength }
    })
    $stored = @(Get-NetRoute -PolicyStore PersistentStore | Where-Object { $_.AddressFamily -eq 'IPv4' })
    $active = @(Get-NetRoute -PolicyStore ActiveStore | Where-Object { $_.AddressFamily -eq 'IPv4' })
    $rows = @(foreach ($r in $active) {
        $saved = @($stored | Where-Object {
            $_.InterfaceIndex -eq $r.InterfaceIndex -and $_.DestinationPrefix -eq $r.DestinationPrefix -and $_.NextHop -eq $r.NextHop
        })
        $consistent = $saved.Count -eq 0 -or ($saved.Count -eq 1 -and $saved[0].RouteMetric -eq $r.RouteMetric -and $saved[0].Protocol -eq $r.Protocol)
        [ordered]@{
            dest=$r.DestinationPrefix; gateway=$r.NextHop; index=[int]$r.InterfaceIndex
            metric=[int]$r.RouteMetric; keep=($saved.Count -gt 0)
            manual=([int]$r.Protocol -eq 3 -and $consistent)
            alias=$r.InterfaceAlias
        }
    })
    [ordered]@{ cards=$cards; rows=$rows }
}
function Get-ExactEntry($r, $store) {
    Get-NetRoute -PolicyStore $store | Where-Object { $_.AddressFamily -eq 'IPv4' } | Where-Object {
        $_.DestinationPrefix -eq $r.dest -and $_.InterfaceIndex -eq $r.index -and $_.NextHop -eq $r.gateway
    }
}
function Test-SameEntry($entry,$r) {
    $entry.RouteMetric -eq $r.metric -and [int]$entry.Protocol -eq 3 -and $entry.InterfaceAlias -eq $r.alias
}
function Assert-Original($r) {
    $live = @(Get-ExactEntry $r ActiveStore)
    $disk = @(Get-ExactEntry $r PersistentStore)
    if ($live.Count -ne 1 -or !(Test-SameEntry $live[0] $r) -or $disk.Count -ne [int]$r.keep -or
        ($r.keep -and !(Test-SameEntry $disk[0] $r))) { throw 'Route changed' }
}
function Remove-ExactEntry($r) {
    Assert-Original $r
    foreach ($store in @('PersistentStore','ActiveStore')) {
        if ($store -eq 'PersistentStore' -and !$r.keep) { continue }
        $entry = @(Get-ExactEntry $r $store)
        if (!$entry.Count -and $store -eq 'ActiveStore' -and $r.keep) { continue }
        if ($entry.Count -ne 1 -or !(Test-SameEntry $entry[0] $r)) { throw 'Route changed' }
        Remove-NetRoute -InputObject $entry[0] -Confirm:$false -ErrorAction Stop
    }
    if (@(Get-ExactEntry $r ActiveStore).Count -or @(Get-ExactEntry $r PersistentStore).Count) { throw 'Remove incomplete' }
}
function Add-ExactEntry($r) {
    if (@(Get-ExactEntry $r ActiveStore).Count -or @(Get-ExactEntry $r PersistentStore).Count) { throw 'Already exists' }
    $argsNew = @{ DestinationPrefix=$r.dest; InterfaceIndex=[uint32]$r.index; NextHop=$r.gateway; RouteMetric=[uint16]$r.metric }
    if (!$r.keep) { $argsNew.PolicyStore = 'ActiveStore' }
    New-NetRoute @argsNew -ErrorAction Stop | Out-Null
    Assert-Original $r
}
if (!$change) {
    Read-RouteSnapshot | ConvertTo-Json -Depth 5 -Compress
    exit 0
}
$before=$change.before
$after=$change.after
if ($before) { Assert-Original $before }
if ($after) {
    $card=$change.card
    $match=@(Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex $card.index | Where-Object {
        $_.InterfaceAlias -eq $card.name -and $_.IPAddress -eq $card.ip -and $_.PrefixLength -eq $card.prefix -and $_.AddressState -eq 'Preferred'
    })
    if ($match.Count -ne 1) { throw 'Interface changed' }
    foreach ($store in @('ActiveStore','PersistentStore')) {
        $conflicts=@(Get-NetRoute -PolicyStore $store | Where-Object { $_.AddressFamily -eq 'IPv4' } | Where-Object {
            $_.DestinationPrefix -eq $after.dest -and !($before -and $_.DestinationPrefix -eq $before.dest -and
            $_.NextHop -eq $before.gateway -and $_.InterfaceIndex -eq $before.index)
        })
        if ($conflicts.Count) { throw 'Destination already routed' }
    }
}
if ($change.same_key) {
    Remove-ExactEntry $before
    try { Add-ExactEntry $after }
    catch {
        # Restore only if both stores are unambiguously empty.
        if (!@(Get-ExactEntry $before ActiveStore).Count -and !@(Get-ExactEntry $before PersistentStore).Count) {
            Add-ExactEntry $before
        }
        throw
    }
} else {
    if ($after) { Add-ExactEntry $after }
    if ($before) { Remove-ExactEntry $before }
}
exit 0

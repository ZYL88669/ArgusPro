# ArgusPro. No expression evaluation or command text is accepted from the UI.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Import-Module "$PSHOME\Modules\NetTCPIP\NetTCPIP.psd1" -ErrorAction Stop

$DefaultDestination = '0.0.0.0/0'
$KnownErrors = @(
    'invalid', 'adapter', 'stale', 'duplicate', 'readError', 'writeError',
    'cancelled', 'protected', 'timeout', 'rollbackError'
)

function Get-KnownError($record) {
    $text = [string]$record.Exception.Message
    if ($KnownErrors -contains $text) { return $text }
    return 'writeError'
}

function Read-RouteSnapshot {
    try {
        $cards = @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction Stop | Where-Object {
            $_.AddressState -eq 'Preferred' -and $_.IPAddress -notlike '127.*'
        } | ForEach-Object {
            [ordered]@{
                index = [int]$_.InterfaceIndex
                name = $_.InterfaceAlias
                ip = $_.IPAddress
                prefix = [int]$_.PrefixLength
            }
        })
        $interfaceRows = @(Get-NetIPInterface -AddressFamily IPv4 -PolicyStore ActiveStore -ErrorAction Stop)
        $interfaces = @(foreach ($item in $interfaceRows) {
            [ordered]@{
                index = [int]$item.InterfaceIndex
                metric = [uint32]$item.InterfaceMetric
                automatic = ($item.AutomaticMetric -eq 'Enabled')
                connected = ($item.ConnectionState -eq 'Connected')
            }
        })
        $stored = @(Get-NetRoute -PolicyStore PersistentStore -ErrorAction Stop | Where-Object {
            $_.AddressFamily -eq 'IPv4'
        })
        $active = @(Get-NetRoute -PolicyStore ActiveStore -ErrorAction Stop | Where-Object {
            $_.AddressFamily -eq 'IPv4'
        })
        $rows = @(foreach ($route in $active) {
            $saved = @($stored | Where-Object {
                $_.InterfaceIndex -eq $route.InterfaceIndex -and
                $_.DestinationPrefix -eq $route.DestinationPrefix -and
                $_.NextHop -eq $route.NextHop
            })
            $consistent = $saved.Count -eq 0 -or (
                $saved.Count -eq 1 -and
                $saved[0].RouteMetric -eq $route.RouteMetric -and
                $saved[0].Protocol -eq $route.Protocol
            )
            [ordered]@{
                dest = $route.DestinationPrefix
                gateway = $route.NextHop
                index = [int]$route.InterfaceIndex
                metric = [int]$route.RouteMetric
                keep = ($saved.Count -gt 0)
                manual = ([int]$route.Protocol -eq 3 -and $consistent)
                alias = $route.InterfaceAlias
            }
        })
        return [ordered]@{ cards = $cards; rows = $rows; interfaces = $interfaces }
    } catch {
        throw 'readError'
    }
}

function Get-ExactEntry($route, $store) {
    return @(Get-NetRoute -PolicyStore $store -ErrorAction Stop | Where-Object {
        $_.AddressFamily -eq 'IPv4' -and
        $_.DestinationPrefix -eq $route.dest -and
        [uint32]$_.InterfaceIndex -eq [uint32]$route.index -and
        $_.NextHop -eq $route.gateway
    })
}

function Test-SameEntry($entry, $route) {
    return (
        [int]$entry.RouteMetric -eq [int]$route.metric -and
        [int]$entry.Protocol -eq 3 -and
        $entry.InterfaceAlias -eq $route.alias
    )
}

function Test-ActiveExact($route) {
    $live = @(Get-ExactEntry $route 'ActiveStore')
    return ($live.Count -eq 1 -and (Test-SameEntry $live[0] $route))
}

function Test-PersistentExact($route) {
    $disk = @(Get-ExactEntry $route 'PersistentStore')
    return ($disk.Count -eq 1 -and (Test-SameEntry $disk[0] $route))
}

function Test-RouteInstalled($route) {
    $live = @(Get-ExactEntry $route 'ActiveStore')
    $disk = @(Get-ExactEntry $route 'PersistentStore')
    if ($live.Count -ne 1 -or !(Test-SameEntry $live[0] $route)) { return $false }
    if ($route.keep) {
        return ($disk.Count -eq 1 -and (Test-SameEntry $disk[0] $route))
    }
    return ($disk.Count -eq 0)
}

function Test-RouteAbsent($route) {
    return (
        @(Get-ExactEntry $route 'ActiveStore').Count -eq 0 -and
        @(Get-ExactEntry $route 'PersistentStore').Count -eq 0
    )
}

function Assert-Original($route) {
    $live = @(Get-ExactEntry $route 'ActiveStore')
    $disk = @(Get-ExactEntry $route 'PersistentStore')
    if (
        $live.Count -ne 1 -or !(Test-SameEntry $live[0] $route) -or
        $disk.Count -ne [int]$route.keep -or
        ($route.keep -and !(Test-SameEntry $disk[0] $route))
    ) {
        throw 'stale'
    }
}

function Add-ExactEntry($route) {
    if (!(Test-RouteAbsent $route)) { throw 'duplicate' }
    $params = @{
        DestinationPrefix = $route.dest
        InterfaceIndex = [uint32]$route.index
        NextHop = $route.gateway
        RouteMetric = [uint16]$route.metric
    }
    if (!$route.keep) { $params.PolicyStore = 'ActiveStore' }
    try {
        New-NetRoute @params -ErrorAction Stop | Out-Null
        if (!(Test-RouteInstalled $route)) { throw 'writeError' }
    } catch {
        $failure = Get-KnownError $_
        try {
            foreach ($store in @('PersistentStore', 'ActiveStore')) {
                $found = @(Get-ExactEntry $route $store)
                if ($found.Count -gt 1) { throw 'rollbackError' }
                if ($found.Count -eq 1) {
                    if (!(Test-SameEntry $found[0] $route)) { throw 'rollbackError' }
                    Remove-NetRoute -InputObject $found[0] -Confirm:$false -ErrorAction Stop
                }
            }
            if (!(Test-RouteAbsent $route)) { throw 'rollbackError' }
        } catch {
            throw 'rollbackError'
        }
        throw $failure
    }
}

function Restore-PersistentOnly($route) {
    if (@(Get-ExactEntry $route 'PersistentStore').Count -ne 0) {
        throw 'rollbackError'
    }
    $live = @(Get-ExactEntry $route 'ActiveStore')
    if ($live.Count -ne 1 -or !(Test-SameEntry $live[0] $route)) {
        throw 'rollbackError'
    }
    Remove-NetRoute -InputObject $live[0] -Confirm:$false -ErrorAction Stop
    if (!(Test-RouteAbsent $route)) {
        throw 'rollbackError'
    }
    Add-ExactEntry $route
    if (!(Test-ActiveExact $route) -or !(Test-PersistentExact $route)) {
        throw 'rollbackError'
    }
}

function Get-RouteStoreState($route, $store) {
    $found = @(Get-ExactEntry $route $store)
    if ($found.Count -eq 0) { return 'absent' }
    if ($found.Count -eq 1 -and (Test-SameEntry $found[0] $route)) {
        return 'exact'
    }
    return 'other'
}

function Restore-ActiveOnly($route) {
    if (!(Test-PersistentExact $route) -or @(Get-ExactEntry $route 'ActiveStore').Count) {
        throw 'rollbackError'
    }
    $params = @{
        DestinationPrefix = $route.dest
        InterfaceIndex = [uint32]$route.index
        NextHop = $route.gateway
        RouteMetric = [uint16]$route.metric
        PolicyStore = 'ActiveStore'
    }
    New-NetRoute @params -ErrorAction Stop | Out-Null
    if (!(Test-RouteInstalled $route)) {
        throw 'rollbackError'
    }
}

function Restore-AfterRemoveFailure($route) {
    $active = Get-RouteStoreState $route 'ActiveStore'
    $persistent = Get-RouteStoreState $route 'PersistentStore'
    if ($active -eq 'other' -or $persistent -eq 'other') {
        throw 'rollbackError'
    }
    if ([bool]$route.keep) {
        if ($active -eq 'exact' -and $persistent -eq 'exact') {
            return
        }
        if ($active -eq 'exact' -and $persistent -eq 'absent') {
            Restore-PersistentOnly $route
            return
        }
        if ($active -eq 'absent' -and $persistent -eq 'exact') {
            Restore-ActiveOnly $route
            return
        }
        if ($active -eq 'absent' -and $persistent -eq 'absent') {
            Add-ExactEntry $route
            return
        }
        throw 'rollbackError'
    }
    if ($persistent -ne 'absent') {
        throw 'rollbackError'
    }
    if ($active -eq 'exact') {
        return
    }
    if ($active -eq 'absent') {
        Add-ExactEntry $route
        return
    }
    throw 'rollbackError'
}

function Remove-ExactEntry($route) {
    Assert-Original $route
    try {
        if ($route.keep) {
            $disk = @(Get-ExactEntry $route 'PersistentStore')
            if ($disk.Count -ne 1 -or !(Test-SameEntry $disk[0] $route)) { throw 'stale' }
            Remove-NetRoute -InputObject $disk[0] -Confirm:$false -ErrorAction Stop
            $live = @(Get-ExactEntry $route 'ActiveStore')
            if ($live.Count -eq 0) {
                if (!(Test-RouteAbsent $route)) { throw 'writeError' }
                return
            }
        }
        $live = @(Get-ExactEntry $route 'ActiveStore')
        if ($live.Count -ne 1 -or !(Test-SameEntry $live[0] $route)) { throw 'stale' }
        Remove-NetRoute -InputObject $live[0] -Confirm:$false -ErrorAction Stop
        if (!(Test-RouteAbsent $route)) { throw 'writeError' }
    } catch {
        $failure = Get-KnownError $_
        try {
            Restore-AfterRemoveFailure $route
        } catch {
            throw 'rollbackError'
        }
        throw $failure
    }
}

function Test-RouteEqual($left, $right) {
    if ($null -eq $left -or $null -eq $right) {
        return ($null -eq $left -and $null -eq $right)
    }
    return (
        $left.dest -eq $right.dest -and
        $left.gateway -eq $right.gateway -and
        [uint32]$left.index -eq [uint32]$right.index -and
        [int]$left.metric -eq [int]$right.metric -and
        [bool]$left.keep -eq [bool]$right.keep -and
        [bool]$left.manual -eq [bool]$right.manual -and
        $left.alias -eq $right.alias
    )
}

function Test-RouteSameKey($left, $right) {
    if ($null -eq $left -or $null -eq $right) { return $false }
    return (
        $left.dest -eq $right.dest -and
        [uint32]$left.index -eq [uint32]$right.index -and
        $left.gateway -eq $right.gateway
    )
}

function Test-RouteValidMetric($metric) {
    if ($null -eq $metric) { return $false }
    $value = [int64]$metric
    return ($value -ge 0 -and $value -le 9999)
}

function Get-MetricRequest($plan) {
    if ($null -eq $plan.new_metric) { throw 'invalid' }
    if ($plan.new_metric -is [string]) {
        if ($plan.new_metric -eq 'Unchanged') { return @{ mode = 'unchanged'; metric = [uint32]0 } }
        if ($plan.new_metric -eq 'Auto') { return @{ mode = 'auto'; metric = [uint32]0 } }
        throw 'invalid'
    }
    $manual = $plan.new_metric.PSObject.Properties['Manual']
    if ($null -eq $manual) { throw 'invalid' }
    $value = [int64]$manual.Value
    if ($value -lt 1 -or $value -gt 9999) { throw 'invalid' }
    return @{ mode = 'manual'; metric = [uint32]$value }
}

function Test-MetricWillChange($request, $interface) {
    if ($request.mode -eq 'unchanged') { return $false }
    if ($request.mode -eq 'auto') { return (-not [bool]$interface.automatic) }
    return ([bool]$interface.automatic -or [uint32]$interface.metric -ne [uint32]$request.metric)
}

function Convert-IpNumber($ip) {
    try {
        $bytes = [Net.IPAddress]::Parse([string]$ip).GetAddressBytes()
        if ($bytes.Length -ne 4) { throw 'invalid' }
        [Array]::Reverse($bytes)
        return [uint64][BitConverter]::ToUInt32($bytes, 0)
    } catch {
        throw 'invalid'
    }
}

function Get-PrefixMask([int]$prefix) {
    if ($prefix -le 0) { return [uint64]0 }
    if ($prefix -ge 32) { return [uint64]4294967295 }
    $low = ([uint64]1 -shl $prefix) - 1
    return [uint64]($low -shl (32 - $prefix))
}

function Test-UnicastGateway($gateway) {
    try {
        $bytes = [Net.IPAddress]::Parse([string]$gateway).GetAddressBytes()
        if ($bytes.Length -ne 4) { return $false }
        $first = [int]$bytes[0]
        return ($first -ne 0 -and $first -ne 127 -and $first -lt 224)
    } catch {
        return $false
    }
}

function Test-EgressGateway($gateway) {
    return ($gateway -eq '0.0.0.0' -or (Test-UnicastGateway $gateway))
}

function Test-SameSubnet($left, $right, [int]$prefix) {
    $mask = Get-PrefixMask $prefix
    return (
        ([uint64](Convert-IpNumber $left) -band $mask) -eq
        ([uint64](Convert-IpNumber $right) -band $mask)
    )
}

function Test-NetworkAddress($ip, [int]$prefix) {
    $mask = Get-PrefixMask $prefix
    $hostMask = [uint64]4294967295 - $mask
    return (([uint64](Convert-IpNumber $ip) -band $hostMask) -eq 0)
}

function Test-BroadcastAddress($ip, [int]$prefix) {
    $mask = Get-PrefixMask $prefix
    $hostMask = [uint64]4294967295 - $mask
    return (([uint64](Convert-IpNumber $ip) -band $hostMask) -eq $hostMask)
}

function Test-SameCard($left, $right) {
    return (
        [uint32]$left.index -eq [uint32]$right.index -and
        $left.name -eq $right.name -and
        $left.ip -eq $right.ip -and
        [int]$left.prefix -eq [int]$right.prefix
    )
}

function Assert-CardForRoute($card, $route, $interface, $snapshot) {
    if ($null -eq $card) { throw 'adapter' }
    if (
        [uint32]$card.index -ne [uint32]$interface.index -or
        [uint32]$card.index -ne [uint32]$route.index -or
        $card.name -ne $route.alias -or
        [int]$card.prefix -le 0 -or [int]$card.prefix -gt 32
    ) {
        throw 'adapter'
    }
    $matches = @($snapshot.cards | Where-Object { Test-SameCard $_ $card })
    if ($matches.Count -ne 1) { throw 'adapter' }
    if (!(Test-UnicastGateway $route.gateway)) { throw 'adapter' }
    if (@($snapshot.cards | Where-Object { $_.ip -eq $route.gateway }).Count) {
        throw 'adapter'
    }
    if (!(Test-SameSubnet $card.ip $route.gateway ([int]$card.prefix))) {
        throw 'adapter'
    }
    if ([int]$card.prefix -lt 31 -and (
        (Test-NetworkAddress $route.gateway ([int]$card.prefix)) -or
        (Test-BroadcastAddress $route.gateway ([int]$card.prefix))
    )) {
        throw 'adapter'
    }
}

function Find-SnapshotInterface($snapshot, [uint32]$index) {
    return @($snapshot.interfaces | Where-Object { [uint32]$_.index -eq $index })
}

function Test-SameInterfaceSnapshot($left, $right) {
    return (
        [uint32]$left.index -eq [uint32]$right.index -and
        [uint32]$left.metric -eq [uint32]$right.metric -and
        [bool]$left.automatic -eq [bool]$right.automatic -and
        [bool]$left.connected -eq [bool]$right.connected
    )
}

function Test-OriginalInterface($actual, $interface) {
    return (
        [uint32]$actual.index -eq [uint32]$interface.index -and
        [uint32]$actual.metric -eq [uint32]$interface.metric -and
        [bool]$actual.automatic -eq [bool]$interface.automatic
    )
}

function Test-AppliedInterface($actual, $interface, $request) {
    if ([uint32]$actual.index -ne [uint32]$interface.index) { return $false }
    if ($request.mode -eq 'unchanged') {
        return (
            [uint32]$actual.metric -eq [uint32]$interface.metric -and
            [bool]$actual.automatic -eq [bool]$interface.automatic
        )
    }
    if ($request.mode -eq 'auto') { return [bool]$actual.automatic }
    return (
        -not [bool]$actual.automatic -and
        [uint32]$actual.metric -eq [uint32]$request.metric
    )
}

function Test-RouteUsable($route, $snapshot) {
    if ($route.dest -ne $DefaultDestination) { return $false }
    if (!(Test-EgressGateway $route.gateway)) { return $false }
    $matches = @(Find-SnapshotInterface $snapshot ([uint32]$route.index))
    return ($matches.Count -eq 1 -and [bool]$matches[0].connected)
}

function Test-LocalConnected($snapshot) {
    foreach ($route in @($snapshot.rows)) {
        if (Test-RouteUsable $route $snapshot) { return $true }
    }
    return $false
}

function Assert-PlanCurrent($plan, $snapshot) {
    $before = $plan.before
    $after = $plan.after
    if ($null -eq $before -and $null -eq $after) { throw 'invalid' }
    if (
        ($null -ne $before -and $before.dest -ne $DefaultDestination) -or
        ($null -ne $after -and $after.dest -ne $DefaultDestination)
    ) {
        throw 'invalid'
    }
    $request = Get-MetricRequest $plan
    $routeChanged = -not (Test-RouteEqual $before $after)
    $interfaceChanged = Test-MetricWillChange $request $plan.interface
    if (-not $routeChanged -and -not $interfaceChanged) { throw 'invalid' }

    $target = if ($null -ne $after) { $after } else { $before }
    if ([uint32]$plan.interface.index -ne [uint32]$target.index) { throw 'adapter' }
    $interfaces = @(Find-SnapshotInterface $snapshot ([uint32]$plan.interface.index))
    if (
        $interfaces.Count -ne 1 -or
        !(Test-SameInterfaceSnapshot $interfaces[0] $plan.interface)
    ) {
        throw 'stale'
    }

    if ($null -ne $before) {
        $matches = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $before })
        if ($matches.Count -gt 1) { throw 'duplicate' }
        if ($matches.Count -ne 1 -or !(Test-RouteEqual $matches[0] $before)) { throw 'stale' }
    }

    if ($routeChanged) {
        if ($null -ne $before) {
            if (![bool]$before.manual) { throw 'protected' }
            if (!(Test-RouteValidMetric $before.metric)) { throw 'invalid' }
        }
        if ($null -ne $after) {
            if (
                ![bool]$after.manual -or
                [uint32]$after.index -eq 0 -or
                !(Test-RouteValidMetric $after.metric) -or
                !(Test-UnicastGateway $after.gateway)
            ) {
                throw 'invalid'
            }
            $needsCard = (
                $null -eq $before -or
                [uint32]$before.index -ne [uint32]$after.index -or
                $before.gateway -ne $after.gateway -or
                $before.alias -ne $after.alias
            )
            if ($needsCard -and $null -eq $plan.card) { throw 'adapter' }
            if ($null -ne $plan.card) {
                Assert-CardForRoute $plan.card $after $plan.interface $snapshot
            }
        } elseif ($null -ne $plan.card) {
            throw 'invalid'
        }
        if ($null -ne $after) {
            $duplicates = @($snapshot.rows | Where-Object {
                -not ($null -ne $before -and (Test-RouteEqual $_ $before)) -and
                (Test-RouteSameKey $_ $after)
            })
            if ($duplicates.Count) { throw 'duplicate' }
        }
    } elseif ($null -ne $plan.card) {
        if ($null -eq $after) { throw 'invalid' }
        Assert-CardForRoute $plan.card $after $plan.interface $snapshot
    }

    if ($routeChanged) {
        $wasUsable = ($null -ne $before -and (Test-RouteUsable $before $snapshot))
        $anotherUsable = @($snapshot.rows | Where-Object {
            -not ($null -ne $before -and (Test-RouteEqual $_ $before)) -and
            (Test-RouteUsable $_ $snapshot)
        }).Count -gt 0
        $willBeUsable = (
            $null -ne $after -and
            [bool]$plan.interface.connected -and
            (Test-EgressGateway $after.gateway)
        )
        if ($wasUsable -and !$anotherUsable -and !$willBeUsable) { throw 'protected' }
    }

    return @{
        snapshot = $snapshot
        request = $request
        routeChanged = $routeChanged
        interfaceChanged = $interfaceChanged
    }
}

function Get-InterfaceActual([uint32]$index) {
    $items = @(Get-NetIPInterface -AddressFamily IPv4 -PolicyStore ActiveStore -InterfaceIndex $index -ErrorAction Stop)
    if ($items.Count -ne 1) { throw 'stale' }
    return [ordered]@{
        index = [uint32]$items[0].InterfaceIndex
        metric = [uint32]$items[0].InterfaceMetric
        automatic = ($items[0].AutomaticMetric -eq 'Enabled')
        connected = ($items[0].ConnectionState -eq 'Connected')
    }
}

function Set-InterfaceTarget($plan, $request) {
    $index = [uint32]$plan.interface.index
    if ($request.mode -eq 'auto') {
        Set-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $index -PolicyStore ActiveStore -AutomaticMetric Enabled -ErrorAction Stop | Out-Null
    } elseif ($request.mode -eq 'manual') {
        Set-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $index -PolicyStore ActiveStore -AutomaticMetric Disabled -InterfaceMetric ([uint32]$request.metric) -ErrorAction Stop | Out-Null
    }
}

function Set-InterfaceOriginal($plan) {
    $index = [uint32]$plan.interface.index
    if ([bool]$plan.interface.automatic) {
        Set-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $index -PolicyStore ActiveStore -AutomaticMetric Enabled -ErrorAction Stop | Out-Null
    } else {
        Set-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $index -PolicyStore ActiveStore -AutomaticMetric Disabled -InterfaceMetric ([uint32]$plan.interface.metric) -ErrorAction Stop | Out-Null
    }
}

function Restore-InterfaceExact($plan, $request) {
    $actual = Get-InterfaceActual ([uint32]$plan.interface.index)
    if (Test-OriginalInterface $actual $plan.interface) { return }
    if (!(Test-AppliedInterface $actual $plan.interface $request)) {
        throw 'rollbackError'
    }
    Set-InterfaceOriginal $plan
    $actual = Get-InterfaceActual ([uint32]$plan.interface.index)
    if (!(Test-OriginalInterface $actual $plan.interface)) { throw 'rollbackError' }
}

function Test-RouteAppliedSnapshot($plan, $snapshot) {
    $before = $plan.before
    $after = $plan.after
    if (Test-RouteEqual $before $after) {
        if ($null -eq $before) { return $false }
        $matches = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $before })
        return ($matches.Count -eq 1 -and (Test-RouteEqual $matches[0] $before))
    }
    if ($null -ne $after) {
        $matches = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $after })
        if ($matches.Count -ne 1 -or !(Test-RouteEqual $matches[0] $after)) { return $false }
        if ($null -ne $before -and !(Test-RouteSameKey $before $after)) {
            return (@($snapshot.rows | Where-Object { Test-RouteSameKey $_ $before }).Count -eq 0)
        }
        return $true
    }
    if ($null -ne $before) {
        return (@($snapshot.rows | Where-Object { Test-RouteSameKey $_ $before }).Count -eq 0)
    }
    return $false
}

function Test-RestoredSnapshot($plan, $snapshot) {
    return (
        (Test-InterfaceRestoredSnapshot $plan $snapshot) -and
        (Test-RouteRestoredSnapshot $plan $snapshot)
    )
}

function Test-InterfaceRestoredSnapshot($plan, $snapshot) {
    $interfaces = @(Find-SnapshotInterface $snapshot ([uint32]$plan.interface.index))
    return ($interfaces.Count -eq 1 -and (Test-OriginalInterface $interfaces[0] $plan.interface))
}

function Test-RouteRestoredSnapshot($plan, $snapshot) {
    if ($null -ne $plan.before) {
        $matches = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.before })
        if ($matches.Count -ne 1 -or !(Test-RouteEqual $matches[0] $plan.before)) {
            return $false
        }
        if ($null -ne $plan.after -and !(Test-RouteSameKey $plan.before $plan.after)) {
            return (@($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.after }).Count -eq 0)
        }
        return $true
    }
    if ($null -ne $plan.after) {
        return (@($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.after }).Count -eq 0)
    }
    return $false
}

function Test-AppliedSnapshot($plan, $request, $snapshot) {
    $routeChanged = -not (Test-RouteEqual $plan.before $plan.after)
    $interfaceChanged = Test-MetricWillChange $request $plan.interface
    if ($routeChanged -and !(Test-RouteAppliedSnapshot $plan $snapshot)) {
        return $false
    }
    if ($interfaceChanged) {
        $interfaces = @(Find-SnapshotInterface $snapshot ([uint32]$plan.interface.index))
        if (
            $interfaces.Count -ne 1 -or
            !(Test-AppliedInterface $interfaces[0] $plan.interface $request)
        ) {
            return $false
        }
    }
    return $true
}

function Invoke-Undo($plan, $undo, $request) {
    for ($i = $undo.Count - 1; $i -ge 0; $i--) {
        switch ($undo[$i]) {
            'remove-after' {
                if (!(Test-RouteInstalled $plan.after)) { throw 'rollbackError' }
                Remove-ExactEntry $plan.after
            }
            'add-before' {
                if (!(Test-RouteAbsent $plan.before)) { throw 'rollbackError' }
                Add-ExactEntry $plan.before
            }
            'restore-interface' {
                Restore-InterfaceExact $plan $request
            }
            default { throw 'rollbackError' }
        }
    }
    if ($undo.Count) {
        $snapshot = Read-RouteSnapshot
        $routeTouched = ($undo -contains 'remove-after' -or $undo -contains 'add-before')
        $interfaceTouched = ($undo -contains 'restore-interface')
        if (
            ($routeTouched -and !(Test-RouteRestoredSnapshot $plan $snapshot)) -or
            ($interfaceTouched -and !(Test-InterfaceRestoredSnapshot $plan $snapshot))
        ) {
            throw 'rollbackError'
        }
    }
}

function Invoke-DefaultApply($plan) {
    $snapshot = Read-RouteSnapshot
    $context = Assert-PlanCurrent $plan $snapshot
    $before = $plan.before
    $after = $plan.after
    $undo = @()
    try {
        if ($context.routeChanged) {
            if ($null -eq $before) {
                Add-ExactEntry $after
                $undo += 'remove-after'
            } elseif ($null -eq $after) {
                Remove-ExactEntry $before
                $undo += 'add-before'
            } elseif (Test-RouteSameKey $before $after) {
                Remove-ExactEntry $before
                $undo += 'add-before'
                Add-ExactEntry $after
                $undo += 'remove-after'
            } else {
                Add-ExactEntry $after
                $undo += 'remove-after'
                Remove-ExactEntry $before
                $undo += 'add-before'
            }
        }
        if ($context.interfaceChanged) {
            $actual = Get-InterfaceActual ([uint32]$plan.interface.index)
            if (!(Test-SameInterfaceSnapshot $actual $plan.interface)) { throw 'stale' }
            $undo += 'restore-interface'
            Set-InterfaceTarget $plan $context.request
            $actual = Get-InterfaceActual ([uint32]$plan.interface.index)
            if (!(Test-AppliedInterface $actual $plan.interface $context.request)) {
                throw 'writeError'
            }
        }
        $final = Read-RouteSnapshot
        if (!(Test-AppliedSnapshot $plan $context.request $final)) { throw 'writeError' }
        return @{ ok = $true; connected = (Test-LocalConnected $final) }
    } catch {
        $failure = Get-KnownError $_
        try {
            Invoke-Undo $plan $undo $context.request
        } catch {
            throw 'rollbackError'
        }
        throw $failure
    }
}

function Test-RouteAppliedLive($plan) {
    $before = $plan.before
    $after = $plan.after
    if (Test-RouteEqual $before $after) { return $true }
    if ($null -ne $after) {
        if (!(Test-RouteInstalled $after)) { return $false }
        if (
            $null -ne $before -and
            !(Test-RouteSameKey $before $after) -and
            !(Test-RouteAbsent $before)
        ) {
            return $false
        }
        return $true
    }
    if ($null -ne $before) { return (Test-RouteAbsent $before) }
    return $false
}

function Restore-RouteExact($plan) {
    $before = $plan.before
    $after = $plan.after
    if (Test-RouteEqual $before $after) { return }
    if (!(Test-RouteAppliedLive $plan)) { throw 'rollbackError' }
    $removedAfter = $false
    try {
        if ($null -ne $after) {
            Remove-ExactEntry $after
            $removedAfter = $true
        }
        if ($null -ne $before) {
            Add-ExactEntry $before
        }
    } catch {
        if ($removedAfter -and (Test-RouteAbsent $after)) {
            try { Add-ExactEntry $after } catch {}
        }
        throw 'rollbackError'
    }
}

function Invoke-DefaultRollback($plan) {
    $snapshot = Read-RouteSnapshot
    if (Test-RestoredSnapshot $plan $snapshot) { return @{ ok = $true } }
    $request = Get-MetricRequest $plan
    $routeChanged = -not (Test-RouteEqual $plan.before $plan.after)
    $interfaceChanged = Test-MetricWillChange $request $plan.interface
    if (-not $routeChanged -and -not $interfaceChanged) { throw 'rollbackError' }
    $routeState = 'original'
    $interfaceState = 'original'
    $failed = $false

    if ($routeChanged) {
        $routeApplied = Test-RouteAppliedSnapshot $plan $snapshot
        $routeOriginal = $false
        if ($null -ne $plan.before) {
            $matches = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.before })
            $routeOriginal = (
                $matches.Count -eq 1 -and
                (Test-RouteEqual $matches[0] $plan.before) -and
                ($null -eq $plan.after -or (Test-RouteSameKey $plan.before $plan.after) -or
                    @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.after }).Count -eq 0)
            )
        } else {
            $routeOriginal = @($snapshot.rows | Where-Object { Test-RouteSameKey $_ $plan.after }).Count -eq 0
        }
        if ($routeApplied -and -not $routeOriginal) {
            $routeState = 'applied'
        } elseif ($routeOriginal) {
            $routeState = 'original'
        } else {
            $failed = $true
        }
    }

    if ($interfaceChanged) {
        $interfaces = @(Find-SnapshotInterface $snapshot ([uint32]$plan.interface.index))
        if (
            $interfaces.Count -eq 1 -and
            (Test-OriginalInterface $interfaces[0] $plan.interface)
        ) {
            $interfaceState = 'original'
        } elseif (
            $interfaces.Count -eq 1 -and
            (Test-AppliedInterface $interfaces[0] $plan.interface $request)
        ) {
            $interfaceState = 'applied'
        } else {
            $failed = $true
        }
    }

    if ($interfaceState -eq 'applied') {
        try {
            Restore-InterfaceExact $plan $request
        } catch {
            $failed = $true
        }
    }
    if ($routeState -eq 'applied') {
        try {
            Restore-RouteExact $plan
        } catch {
            $failed = $true
        }
    }
    $final = Read-RouteSnapshot
    if (
        ($routeChanged -and !(Test-RouteRestoredSnapshot $plan $final)) -or
        ($interfaceChanged -and !(Test-InterfaceRestoredSnapshot $plan $final))
    ) {
        $failed = $true
    }
    if ($failed) { throw 'rollbackError' }
    return @{ ok = $true }
}

function Invoke-RouteChange($change) {
    $before = $change.before
    $after = $change.after
    if ($null -ne $before) { Assert-Original $before }
    if ($null -ne $after) {
        $card = $change.card
        if ($null -eq $card) { throw 'adapter' }
        $match = @(Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex ([uint32]$card.index) -ErrorAction Stop | Where-Object {
            $_.InterfaceAlias -eq $card.name -and
            $_.IPAddress -eq $card.ip -and
            [int]$_.PrefixLength -eq [int]$card.prefix -and
            $_.AddressState -eq 'Preferred'
        })
        if ($match.Count -ne 1) { throw 'adapter' }
        foreach ($store in @('ActiveStore', 'PersistentStore')) {
            $conflicts = @(Get-NetRoute -PolicyStore $store -ErrorAction Stop | Where-Object {
                $_.AddressFamily -eq 'IPv4' -and
                $_.DestinationPrefix -eq $after.dest -and
                !($null -ne $before -and
                    $_.DestinationPrefix -eq $before.dest -and
                    $_.NextHop -eq $before.gateway -and
                    [uint32]$_.InterfaceIndex -eq [uint32]$before.index)
            })
            if ($conflicts.Count) { throw 'duplicate' }
        }
    }

    if ([bool]$change.same_key) {
        Remove-ExactEntry $before
        try {
            Add-ExactEntry $after
        } catch {
            $failure = Get-KnownError $_
            try {
                if (Test-RouteAbsent $before) { Add-ExactEntry $before }
            } catch {
                throw 'rollbackError'
            }
            throw $failure
        }
        return
    }
    if ($null -ne $before -and $null -ne $after) {
        Add-ExactEntry $after
        try {
            Remove-ExactEntry $before
        } catch {
            $failure = Get-KnownError $_
            try {
                if (Test-RouteInstalled $after) { Remove-ExactEntry $after }
            } catch {
                throw 'rollbackError'
            }
            throw $failure
        }
        return
    }
    if ($null -ne $after) { Add-ExactEntry $after }
    if ($null -ne $before) { Remove-ExactEntry $before }
}

$action = $argusAction
if (!$action) {
    if ($null -ne $change) { $action = 'change' } else { $action = 'snapshot' }
}

if ($action -eq 'snapshot') {
    Read-RouteSnapshot | ConvertTo-Json -Depth 6 -Compress
    exit 0
}

if ($action -eq 'change') {
    Invoke-RouteChange $change
    exit 0
}

try {
    if ($action -eq 'default-apply') {
        $reply = Invoke-DefaultApply $argusPlan
    } elseif ($action -eq 'default-rollback') {
        $reply = Invoke-DefaultRollback $argusPlan
    } else {
        throw 'invalid'
    }
    $output = [ordered]@{ ok = [bool]$reply.ok; connected = [bool]$reply.connected }
    [Console]::Out.WriteLine(($output | ConvertTo-Json -Compress))
    exit 0
} catch {
    $errorText = Get-KnownError $_
    $output = [ordered]@{ ok = $false; error = $errorText }
    [Console]::Out.WriteLine(($output | ConvertTo-Json -Compress))
    exit 1
}

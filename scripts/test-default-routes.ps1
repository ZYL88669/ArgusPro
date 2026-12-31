# Strictly isolated offline regression tests for src-gpui/src/routes.ps1.
# Production code is reduced by the PowerShell parser to constants and function
# definitions, checked against a closed command whitelist, then run only against
# in-memory cmdlet fakes. No network command is imported or invoked.
$ErrorActionPreference = 'Stop'

$script:AllowedNetworkCommands = @(
    'Get-NetIPAddress',
    'Get-NetIPInterface',
    'Get-NetRoute',
    'New-NetRoute',
    'Remove-NetRoute',
    'Set-NetIPInterface'
)
$script:AllowedRuntimeCommands = @(
    'Where-Object',
    'ForEach-Object',
    'Out-Null'
)
$script:RouteFake = $null
$script:ProductionFunctionNames = @()
$script:ProductionSourceHash = ''
$script:SourceName = 'src-gpui/src/routes.ps1'
$script:SourcePath = Join-Path (Split-Path -Parent $PSScriptRoot) 'src-gpui\src\routes.ps1'

function Get-SourceHash([string]$Text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
        return [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '')
    } finally {
        $sha.Dispose()
    }
}

function ConvertTo-SafeRouteSource([string]$Source) {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Source,
        [ref]$tokens,
        [ref]$errors
    )
    if ($errors.Count -gt 0) {
        $first = $errors[0]
        throw "Route source parse error at ${script:SourceName}:$($first.Extent.StartLineNumber)"
    }

    $statements = @($ast.EndBlock.Statements)
    $functions = New-Object System.Collections.ArrayList
    $initializers = New-Object System.Collections.ArrayList
    $functionNames = @{}
    $constantNames = @{}

    foreach ($statement in $statements) {
        if ($statement -is [System.Management.Automation.Language.FunctionDefinitionAst]) {
            if ($functionNames.ContainsKey($statement.Name)) {
                throw "Duplicate route function '$($statement.Name)' at $($script:SourceName):$($statement.Extent.StartLineNumber)"
            }
            $functionNames[$statement.Name] = $true
            $null = $functions.Add($statement)
            continue
        }

        if (
            $statement -is [System.Management.Automation.Language.AssignmentStatementAst] -and
            $statement.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
            @('DefaultDestination', 'KnownErrors') -contains $statement.Left.VariablePath.UserPath
        ) {
            $name = $statement.Left.VariablePath.UserPath
            if ($constantNames.ContainsKey($name)) {
                throw "Duplicate route constant '$name' at $($script:SourceName):$($statement.Extent.StartLineNumber)"
            }
            $unsafe = @($statement.Right.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst] -or
                $node -is [System.Management.Automation.Language.ScriptBlockExpressionAst]
            }, $true))
            if ($unsafe.Count -gt 0) {
                throw "Non-literal route constant '$name' at $($script:SourceName):$($statement.Extent.StartLineNumber)"
            }
            $constantNames[$name] = $true
            $null = $initializers.Add($statement)
        }
    }

    if (!$constantNames.ContainsKey('DefaultDestination') -or !$constantNames.ContainsKey('KnownErrors')) {
        throw "Route source constants are incomplete at $($script:SourceName):1"
    }

    $allCommands = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.CommandAst]
    }, $true))
    foreach ($command in $allCommands) {
        $name = $command.GetCommandName()
        if ([string]::IsNullOrEmpty($name)) {
            throw "Dynamic command invocation is not allowed at $($script:SourceName):$($command.Extent.StartLineNumber)"
        }
        if ($name.Contains('\')) {
            throw "Module-qualified command '$name' is not allowed at $($script:SourceName):$($command.Extent.StartLineNumber)"
        }
        if (!$functionNames.ContainsKey($name) -and $name -match '(?i)-net') {
            if ($script:AllowedNetworkCommands -notcontains $name) {
                throw "Unapproved network command '$name' at $($script:SourceName):$($command.Extent.StartLineNumber)"
            }
        }
    }

    $lines = $Source -split "\r?\n"
    $safeLines = New-Object 'string[]' $lines.Count
    for ($index = 0; $index -lt $safeLines.Count; $index++) {
        $safeLines[$index] = ''
    }
    foreach ($node in @($initializers.ToArray()) + @($functions.ToArray())) {
        for ($line = $node.Extent.StartLineNumber; $line -le $node.Extent.EndLineNumber; $line++) {
            $safeLines[$line - 1] = $lines[$line - 1]
        }
    }
    $safeCode = $safeLines -join "`n"

    $safeTokens = $null
    $safeErrors = $null
    $safeAst = [System.Management.Automation.Language.Parser]::ParseInput(
        $safeCode,
        [ref]$safeTokens,
        [ref]$safeErrors
    )
    if ($safeErrors.Count -gt 0) {
        throw "Sanitized route source did not parse at $($script:SourceName):$($safeErrors[0].Extent.StartLineNumber)"
    }

    $exits = @($safeAst.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.ExitStatementAst]
    }, $true))
    if ($exits.Count -gt 0) {
        throw "Exit statement is not allowed in executable route code at $($script:SourceName):$($exits[0].Extent.StartLineNumber)"
    }

    $allowedCommands = @{}
    foreach ($name in @($functionNames.Keys) + $script:AllowedNetworkCommands + $script:AllowedRuntimeCommands) {
        $allowedCommands[$name] = $true
    }
    $safeCommands = @($safeAst.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.CommandAst]
    }, $true))
    foreach ($command in $safeCommands) {
        $name = $command.GetCommandName()
        if ([string]::IsNullOrEmpty($name)) {
            throw "Dynamic command invocation is not allowed at $($script:SourceName):$($command.Extent.StartLineNumber)"
        }
        if (!$allowedCommands.ContainsKey($name)) {
            throw "Command '$name' is not allowlisted at $($script:SourceName):$($command.Extent.StartLineNumber)"
        }
    }

    return [pscustomobject]@{
        Code = $safeCode
        FunctionNames = @($functionNames.Keys)
        Hash = Get-SourceHash $Source
        LineCount = $lines.Count
    }
}

function Initialize-RouteContract {
    $source = Get-Content -LiteralPath $script:SourcePath -Encoding UTF8 -Raw
    $contract = ConvertTo-SafeRouteSource $source
    return [pscustomobject]@{
        Block = [scriptblock]::Create($contract.Code)
        FunctionNames = @($contract.FunctionNames)
        Hash = $contract.Hash
    }
}

function Reset-RouteFake {
    $counts = @{}
    foreach ($name in $script:AllowedNetworkCommands) {
        $counts[$name] = 0
    }
    $script:RouteFake = [pscustomobject]@{
        Cards = New-Object System.Collections.ArrayList
        Interfaces = New-Object System.Collections.ArrayList
        Active = New-Object System.Collections.ArrayList
        Persistent = New-Object System.Collections.ArrayList
        Counts = $counts
        Faults = New-Object System.Collections.ArrayList
        InjectedFired = New-Object System.Collections.ArrayList
        ProtocolViolations = New-Object System.Collections.ArrayList
    }
}

function Get-RouteFake {
    if ($null -eq $script:RouteFake) {
        throw 'Fake route state is not initialized'
    }
    return $script:RouteFake
}

function Get-FakeCallSite {
    foreach ($frame in @(Get-PSCallStack)) {
        if ($script:ProductionFunctionNames -contains $frame.Command) {
            return [pscustomobject]@{
                Function = [string]$frame.Command
                Line = [int]$frame.ScriptLineNumber
            }
        }
    }
    return $null
}

function Add-FakeProtocolViolation([string]$Message) {
    $state = Get-RouteFake
    $site = Get-FakeCallSite
    $line = 0
    $function = ''
    if ($null -ne $site) {
        $line = [int]$site.Line
        $function = [string]$site.Function
    }
    $null = $state.ProtocolViolations.Add([pscustomobject]@{
        Message = $Message
        Line = $line
        Function = $function
    })
    throw "Fake protocol violation: $Message"
}

function Add-FakeCard([int]$Index, [string]$Name, [string]$IP, [int]$Prefix) {
    $state = Get-RouteFake
    $null = $state.Cards.Add([pscustomobject]@{
        Index = [uint32]$Index
        Name = $Name
        IP = $IP
        Prefix = [uint32]$Prefix
    })
}

function Add-FakeInterface(
    [int]$Index,
    [string]$Name,
    [int]$Metric,
    [bool]$Automatic,
    [bool]$Connected,
    [int]$AutoMetric = -1
) {
    $state = Get-RouteFake
    if ($AutoMetric -lt 0) {
        $AutoMetric = $Metric
    }
    $null = $state.Interfaces.Add([pscustomobject]@{
        Index = [uint32]$Index
        Name = $Name
        Metric = [uint32]$Metric
        Automatic = [bool]$Automatic
        AutoMetric = [uint32]$AutoMetric
        Connected = [bool]$Connected
    })
}

function Find-FakeInterface([uint32]$Index) {
    $state = Get-RouteFake
    return @($state.Interfaces | Where-Object { [uint32]$_.Index -eq $Index })
}

function New-FakeRouteRow(
    [string]$Store,
    [string]$Destination,
    [uint32]$Index,
    [string]$Gateway,
    [uint16]$Metric,
    [uint32]$Protocol,
    [string]$Alias
) {
    return [pscustomobject]@{
        AddressFamily = 'IPv4'
        DestinationPrefix = $Destination
        InterfaceIndex = [uint32]$Index
        InterfaceAlias = $Alias
        NextHop = $Gateway
        RouteMetric = [uint16]$Metric
        Protocol = [uint32]$Protocol
        _Store = $Store
    }
}

function Copy-FakeRouteRow($Row, [string]$Store) {
    return New-FakeRouteRow `
        $Store `
        $Row.DestinationPrefix `
        ([uint32]$Row.InterfaceIndex) `
        $Row.NextHop `
        ([uint16]$Row.RouteMetric) `
        ([uint32]$Row.Protocol) `
        $Row.InterfaceAlias
}

function Test-FakeRouteRowEqual($Left, $Right) {
    return (
        $Left.AddressFamily -eq $Right.AddressFamily -and
        $Left.DestinationPrefix -eq $Right.DestinationPrefix -and
        [uint32]$Left.InterfaceIndex -eq [uint32]$Right.InterfaceIndex -and
        $Left.InterfaceAlias -eq $Right.InterfaceAlias -and
        $Left.NextHop -eq $Right.NextHop -and
        [uint16]$Left.RouteMetric -eq [uint16]$Right.RouteMetric -and
        [uint32]$Left.Protocol -eq [uint32]$Right.Protocol
    )
}

function Add-FakeActiveOnlyRoute(
    [string]$Destination,
    [int]$Index,
    [string]$Gateway,
    [int]$Metric,
    [int]$Protocol,
    [string]$Alias
) {
    $state = Get-RouteFake
    $null = $state.Active.Add((New-FakeRouteRow 'ActiveStore' $Destination ([uint32]$Index) $Gateway ([uint16]$Metric) ([uint32]$Protocol) $Alias))
}

function Add-FakePersistentOnlyRoute(
    [string]$Destination,
    [int]$Index,
    [string]$Gateway,
    [int]$Metric,
    [int]$Protocol,
    [string]$Alias
) {
    $state = Get-RouteFake
    $null = $state.Persistent.Add((New-FakeRouteRow 'PersistentStore' $Destination ([uint32]$Index) $Gateway ([uint16]$Metric) ([uint32]$Protocol) $Alias))
}

function Add-FakeStoredRoute(
    [string]$Destination,
    [int]$Index,
    [string]$Gateway,
    [int]$Metric,
    [int]$Protocol,
    [string]$Alias
) {
    Add-FakePersistentOnlyRoute $Destination $Index $Gateway $Metric $Protocol $Alias
    Add-FakeActiveOnlyRoute $Destination $Index $Gateway $Metric $Protocol $Alias
}

function Set-FakeStoredRouteMetric([int]$Index, [int]$Metric) {
    $state = Get-RouteFake
    foreach ($row in @($state.Active) + @($state.Persistent)) {
        if ([uint32]$row.InterfaceIndex -eq [uint32]$Index) {
            $row.RouteMetric = [uint16]$Metric
        }
    }
}

function Set-FakeInterfaceState(
    [int]$Index,
    [int]$Metric,
    [bool]$Automatic,
    [bool]$Connected,
    [int]$AutoMetric = -1
) {
    $items = @(Find-FakeInterface ([uint32]$Index))
    if ($items.Count -ne 1) {
        throw 'Fake interface is missing'
    }
    if ($AutoMetric -lt 0) {
        $AutoMetric = $Metric
    }
    $items[0].Metric = [uint32]$Metric
    $items[0].Automatic = [bool]$Automatic
    $items[0].Connected = [bool]$Connected
    $items[0].AutoMetric = [uint32]$AutoMetric
}

function Add-FakeFault(
    [string]$Id,
    [string]$Command,
    [string]$Phase,
    [int]$Call = 0
) {
    $state = Get-RouteFake
    $null = $state.Faults.Add([pscustomobject]@{
        Id = $Id
        Command = $Command
        Phase = $Phase
        Call = [int]$Call
        Used = $false
    })
}

function Get-FakeFault([string]$Command, [string]$Phase) {
    $state = Get-RouteFake
    $call = [int]$state.Counts[$Command]
    foreach ($fault in $state.Faults) {
        if (
            !$fault.Used -and
            $fault.Command -eq $Command -and
            $fault.Phase -eq $Phase -and
            ([int]$fault.Call -eq 0 -or [int]$fault.Call -eq $call)
        ) {
            $fault.Used = $true
            $null = $state.InjectedFired.Add($fault.Id)
            return $fault
        }
    }
    return $null
}

function Invoke-FakeFault([string]$Command, [string]$Phase) {
    $fault = Get-FakeFault $Command $Phase
    if ($null -ne $fault) {
        throw "Injected route failure: $($fault.Id)"
    }
}

function Get-FakeStore([string]$Store) {
    $state = Get-RouteFake
    if ($Store -eq 'ActiveStore') {
        return ,$state.Active
    }
    if ($Store -eq 'PersistentStore') {
        return ,$state.Persistent
    }
    throw 'Fake route store is invalid'
}

function Get-FakeStoreCount([string]$Store) {
    $state = Get-RouteFake
    if ($Store -eq 'ActiveStore') {
        return [int]$state.Active.Count
    }
    if ($Store -eq 'PersistentStore') {
        return [int]$state.Persistent.Count
    }
    throw 'Fake route store is invalid'
}

function Get-NetIPAddress {
    [CmdletBinding()]
    param(
        [string]$AddressFamily,
        [uint32]$InterfaceIndex
    )
    $bound = $PSBoundParameters
    if (!$bound.ContainsKey('AddressFamily') -or $AddressFamily -ne 'IPv4') {
        Add-FakeProtocolViolation 'Get-NetIPAddress requires -AddressFamily IPv4'
    }
    $state = Get-RouteFake
    $state.Counts['Get-NetIPAddress'] = [int]$state.Counts['Get-NetIPAddress'] + 1
    Invoke-FakeFault 'Get-NetIPAddress' 'before'
    $items = @($state.Cards)
    if ($bound.ContainsKey('InterfaceIndex')) {
        $items = @($items | Where-Object { [uint32]$_.Index -eq [uint32]$InterfaceIndex })
    }
    foreach ($item in $items) {
        [pscustomobject]@{
            AddressFamily = 'IPv4'
            InterfaceIndex = [uint32]$item.Index
            InterfaceAlias = $item.Name
            IPAddress = $item.IP
            PrefixLength = [uint32]$item.Prefix
            AddressState = 'Preferred'
        }
    }
}

function Get-NetIPInterface {
    [CmdletBinding()]
    param(
        [string]$AddressFamily,
        [string]$PolicyStore,
        [uint32]$InterfaceIndex
    )
    $bound = $PSBoundParameters
    if (!$bound.ContainsKey('AddressFamily') -or $AddressFamily -ne 'IPv4') {
        Add-FakeProtocolViolation 'Get-NetIPInterface requires -AddressFamily IPv4'
    }
    if (!$bound.ContainsKey('PolicyStore') -or $PolicyStore -ne 'ActiveStore') {
        throw 'Fake Get-NetIPInterface requires ActiveStore'
    }
    $state = Get-RouteFake
    $state.Counts['Get-NetIPInterface'] = [int]$state.Counts['Get-NetIPInterface'] + 1
    Invoke-FakeFault 'Get-NetIPInterface' 'before'
    $items = @($state.Interfaces)
    if ($bound.ContainsKey('InterfaceIndex')) {
        $items = @($items | Where-Object { [uint32]$_.Index -eq [uint32]$InterfaceIndex })
    }
    foreach ($item in $items) {
        $automatic = 'Disabled'
        if ($item.Automatic) {
            $automatic = 'Enabled'
        }
        $connection = 'Disconnected'
        if ($item.Connected) {
            $connection = 'Connected'
        }
        [pscustomobject]@{
            InterfaceIndex = [uint32]$item.Index
            InterfaceAlias = $item.Name
            InterfaceMetric = [uint32]$item.Metric
            AutomaticMetric = $automatic
            ConnectionState = $connection
        }
    }
}

function Get-NetRoute {
    [CmdletBinding()]
    param(
        [string]$PolicyStore
    )
    $bound = $PSBoundParameters
    if (!$bound.ContainsKey('PolicyStore') -or @('ActiveStore', 'PersistentStore') -notcontains $PolicyStore) {
        throw 'Fake Get-NetRoute requires a known PolicyStore'
    }
    $state = Get-RouteFake
    $state.Counts['Get-NetRoute'] = [int]$state.Counts['Get-NetRoute'] + 1
    Invoke-FakeFault 'Get-NetRoute' 'before'
    $rows = Get-FakeStore $PolicyStore
    foreach ($row in $rows) {
        Copy-FakeRouteRow $row $PolicyStore
    }
}

function New-NetRoute {
    [CmdletBinding()]
    param(
        [string]$DestinationPrefix,
        [uint32]$InterfaceIndex,
        [string]$NextHop,
        [uint16]$RouteMetric,
        [string]$PolicyStore
    )
    $bound = $PSBoundParameters
    foreach ($name in @('DestinationPrefix', 'InterfaceIndex', 'NextHop', 'RouteMetric')) {
        if (!$bound.ContainsKey($name)) {
            throw "Fake New-NetRoute is missing $name"
        }
    }
    $explicitStore = $bound.ContainsKey('PolicyStore')
    if ($explicitStore -and @('ActiveStore', 'PersistentStore') -notcontains $PolicyStore) {
        throw 'Fake New-NetRoute requires a known PolicyStore'
    }
    $interfaces = @(Find-FakeInterface $InterfaceIndex)
    if ($interfaces.Count -ne 1) {
        throw 'Fake New-NetRoute interface is missing'
    }
    $state = Get-RouteFake
    $checkStores = @('ActiveStore', 'PersistentStore')
    if ($explicitStore) {
        $checkStores = @($PolicyStore)
    }
    foreach ($store in $checkStores) {
        $rows = Get-FakeStore $store
        foreach ($row in $rows) {
            if (
                $row.DestinationPrefix -eq $DestinationPrefix -and
                [uint32]$row.InterfaceIndex -eq [uint32]$InterfaceIndex -and
                $row.NextHop -eq $NextHop
            ) {
                throw 'Fake New-NetRoute duplicate route'
            }
        }
    }

    $state.Counts['New-NetRoute'] = [int]$state.Counts['New-NetRoute'] + 1
    Invoke-FakeFault 'New-NetRoute' 'before'

    if (!$explicitStore) {
        $row = New-FakeRouteRow 'PersistentStore' $DestinationPrefix $InterfaceIndex $NextHop $RouteMetric 3 $interfaces[0].Name
        $null = $state.Persistent.Add($row)
        Invoke-FakeFault 'New-NetRoute' 'after-persistent'
        $row = New-FakeRouteRow 'ActiveStore' $DestinationPrefix $InterfaceIndex $NextHop $RouteMetric 3 $interfaces[0].Name
        $null = $state.Active.Add($row)
        Invoke-FakeFault 'New-NetRoute' 'after-active'
        Invoke-FakeFault 'New-NetRoute' 'after'
        return
    }

    $row = New-FakeRouteRow $PolicyStore $DestinationPrefix $InterfaceIndex $NextHop $RouteMetric 3 $interfaces[0].Name
    $list = Get-FakeStore $PolicyStore
    $null = $list.Add($row)
    if ($PolicyStore -eq 'PersistentStore') {
        Invoke-FakeFault 'New-NetRoute' 'after-persistent'
    } else {
        Invoke-FakeFault 'New-NetRoute' 'after-active'
    }
    Invoke-FakeFault 'New-NetRoute' 'after'
}

function Remove-NetRoute {
    [CmdletBinding()]
    param(
        [object]$InputObject,
        [switch]$Confirm
    )
    if ($null -eq $InputObject -or $null -eq $InputObject.PSObject.Properties['_Store']) {
        throw 'Fake Remove-NetRoute requires a route object'
    }
    $store = [string]$InputObject._Store
    $list = Get-FakeStore $store
    $found = -1
    for ($index = 0; $index -lt $list.Count; $index++) {
        if (Test-FakeRouteRowEqual $list[$index] $InputObject) {
            $found = $index
            break
        }
    }
    if ($found -lt 0) {
        throw 'Fake Remove-NetRoute route is missing'
    }

    $state = Get-RouteFake
    $state.Counts['Remove-NetRoute'] = [int]$state.Counts['Remove-NetRoute'] + 1
    Invoke-FakeFault 'Remove-NetRoute' 'before'
    $list.RemoveAt($found)
    Invoke-FakeFault 'Remove-NetRoute' 'after-remove'
    if ($store -eq 'ActiveStore') {
        Invoke-FakeFault 'Remove-NetRoute' 'after-active'
    } else {
        Invoke-FakeFault 'Remove-NetRoute' 'after-persistent'
    }
    Invoke-FakeFault 'Remove-NetRoute' 'after'
}

function Set-NetIPInterface {
    [CmdletBinding()]
    param(
        [string]$AddressFamily,
        [uint32]$InterfaceIndex,
        [string]$PolicyStore,
        [string]$AutomaticMetric,
        [uint32]$InterfaceMetric
    )
    $bound = $PSBoundParameters
    if (!$bound.ContainsKey('AddressFamily') -or $AddressFamily -ne 'IPv4') {
        Add-FakeProtocolViolation 'Set-NetIPInterface requires -AddressFamily IPv4'
    }
    if (!$bound.ContainsKey('PolicyStore') -or $PolicyStore -ne 'ActiveStore') {
        Add-FakeProtocolViolation 'Set-NetIPInterface requires -PolicyStore ActiveStore'
    }
    if (!$bound.ContainsKey('InterfaceIndex') -or !$bound.ContainsKey('AutomaticMetric')) {
        throw 'Fake Set-NetIPInterface is missing required arguments'
    }
    if (@('Enabled', 'Disabled') -notcontains $AutomaticMetric) {
        throw 'Fake Set-NetIPInterface AutomaticMetric is invalid'
    }
    if ($AutomaticMetric -eq 'Disabled' -and !$bound.ContainsKey('InterfaceMetric')) {
        throw 'Fake Set-NetIPInterface Disabled requires InterfaceMetric'
    }
    $items = @(Find-FakeInterface $InterfaceIndex)
    if ($items.Count -ne 1) {
        throw 'Fake Set-NetIPInterface interface is missing'
    }

    $state = Get-RouteFake
    $state.Counts['Set-NetIPInterface'] = [int]$state.Counts['Set-NetIPInterface'] + 1
    Invoke-FakeFault 'Set-NetIPInterface' 'before'

    $item = $items[0]
    if ($AutomaticMetric -eq 'Enabled') {
        $item.Automatic = $true
        $item.Metric = [uint32]$item.AutoMetric
    } else {
        $item.Automatic = $false
        $item.Metric = [uint32]$InterfaceMetric
    }
    Invoke-FakeFault 'Set-NetIPInterface' 'after'
}

function New-TestRoute(
    [string]$Destination = '0.0.0.0/0',
    [string]$Gateway = '192.0.2.1',
    [int]$Index = 11,
    [int]$Metric = 20,
    [bool]$Keep = $true,
    [bool]$Manual = $true,
    [string]$Alias = 'Example A'
) {
    return [pscustomobject]@{
        dest = $Destination
        gateway = $Gateway
        index = [uint32]$Index
        metric = [int]$Metric
        keep = [bool]$Keep
        manual = [bool]$Manual
        alias = $Alias
    }
}

function New-TestInterface(
    [int]$Index = 11,
    [int]$Metric = 25,
    [bool]$Automatic = $false,
    [bool]$Connected = $true
) {
    return [pscustomobject]@{
        index = [uint32]$Index
        metric = [uint32]$Metric
        automatic = [bool]$Automatic
        connected = [bool]$Connected
    }
}

function New-TestCard(
    [int]$Index = 11,
    [string]$Name = 'Example A',
    [string]$IP = '192.0.2.8',
    [int]$Prefix = 24
) {
    return [pscustomobject]@{
        index = [uint32]$Index
        name = $Name
        ip = $IP
        prefix = [int]$Prefix
    }
}

function New-TestPlan($Before, $After, $Card, $Interface, $NewMetric) {
    return [pscustomobject]@{
        before = $Before
        after = $After
        card = $Card
        interface = $Interface
        new_metric = $NewMetric
    }
}

function Initialize-TwoEgress {
    Reset-RouteFake
    Add-FakeCard 11 'Example A' '192.0.2.8' 24
    Add-FakeInterface 11 'Example A' 25 $false $true 25
    Add-FakeCard 12 'Example B' '198.51.100.8' 24
    Add-FakeInterface 12 'Example B' 30 $false $true 30
}

function Initialize-OneDefaultEgress {
    Initialize-TwoEgress
    Add-FakeStoredRoute '0.0.0.0/0' 11 '192.0.2.1' 20 3 'Example A'
}

function Get-TestSnapshotCanonical($Snapshot) {
    $cards = @(foreach ($card in @($Snapshot.cards)) {
        [pscustomobject]@{
            index = [int]$card.index
            name = [string]$card.name
            ip = [string]$card.ip
            prefix = [int]$card.prefix
        }
    })
    $cards = @($cards | Sort-Object { '{0:D10}|{1}' -f [int]$_.index, [string]$_.name })

    $interfaces = @(foreach ($interface in @($Snapshot.interfaces)) {
        [pscustomobject]@{
            index = [int]$interface.index
            metric = [int]$interface.metric
            automatic = [bool]$interface.automatic
            connected = [bool]$interface.connected
        }
    })
    $interfaces = @($interfaces | Sort-Object { '{0:D10}' -f [int]$_.index })

    $rows = @(foreach ($row in @($Snapshot.rows)) {
        [pscustomobject]@{
            dest = [string]$row.dest
            gateway = [string]$row.gateway
            index = [int]$row.index
            metric = [int]$row.metric
            keep = [bool]$row.keep
            manual = [bool]$row.manual
            alias = [string]$row.alias
        }
    })
    $rows = @($rows | Sort-Object {
        '{0}|{1:D10}|{2}' -f [string]$_.dest, [int]$_.index, [string]$_.gateway
    })

    $payload = [ordered]@{
        cards = @($cards)
        interfaces = @($interfaces)
        rows = @($rows)
    }
    return ($payload | ConvertTo-Json -Depth 6 -Compress)
}

function Assert-True([bool]$Condition, [string]$Message) {
    if (!$Condition) {
        throw "Assertion failed: $Message"
    }
}

function Assert-Equal($Actual, $Expected, [string]$Message) {
    if ($Actual -ne $Expected) {
        throw "Assertion failed: $Message"
    }
}

function Test-RouteModelMatchesSnapshot($Route, $Row) {
    return (
        $Route.dest -eq $Row.dest -and
        $Route.gateway -eq $Row.gateway -and
        [uint32]$Route.index -eq [uint32]$Row.index -and
        [int]$Route.metric -eq [int]$Row.metric -and
        [bool]$Route.keep -eq [bool]$Row.keep -and
        [bool]$Route.manual -eq [bool]$Row.manual -and
        $Route.alias -eq $Row.alias
    )
}

function Test-InterfaceModelMatchesSnapshot($Interface, $Actual) {
    return (
        [uint32]$Interface.index -eq [uint32]$Actual.index -and
        [uint32]$Interface.metric -eq [uint32]$Actual.metric -and
        [bool]$Interface.automatic -eq [bool]$Actual.automatic -and
        [bool]$Interface.connected -eq [bool]$Actual.connected
    )
}

function Assert-SnapshotHasRoute($Snapshot, $Route, [string]$Label) {
    $matches = @($Snapshot.rows | Where-Object { Test-RouteModelMatchesSnapshot $Route $_ })
    Assert-True ($matches.Count -eq 1) "$Label`: expected route is missing or ambiguous"
}

function Assert-SnapshotHasInterface($Snapshot, $Interface, [string]$Label) {
    $matches = @($Snapshot.interfaces | Where-Object { Test-InterfaceModelMatchesSnapshot $Interface $_ })
    Assert-True ($matches.Count -eq 1) "$Label`: expected interface state is missing or ambiguous"
}

function Assert-SnapshotCounts(
    $Snapshot,
    [int]$Rows,
    [int]$Cards,
    [int]$Interfaces,
    [string]$Label
) {
    Assert-Equal @($Snapshot.rows).Count $Rows "$Label`: route snapshot count"
    Assert-Equal @($Snapshot.cards).Count $Cards "$Label`: card snapshot count"
    Assert-Equal @($Snapshot.interfaces).Count $Interfaces "$Label`: interface snapshot count"
}

function Assert-SnapshotSame($Left, $Right, [string]$Label) {
    $leftCanonical = Get-TestSnapshotCanonical $Left
    $rightCanonical = Get-TestSnapshotCanonical $Right
    Assert-True ($leftCanonical -ceq $rightCanonical) "$Label`: snapshots differ"
}

function Assert-FakeStores([int]$Active, [int]$Persistent, [string]$Label) {
    Assert-Equal (Get-FakeStoreCount 'ActiveStore') $Active "$Label`: active store count"
    Assert-Equal (Get-FakeStoreCount 'PersistentStore') $Persistent "$Label`: persistent store count"
}

function Get-TestWriteCount {
    $state = Get-RouteFake
    return (
        [int]$state.Counts['New-NetRoute'] +
        [int]$state.Counts['Remove-NetRoute'] +
        [int]$state.Counts['Set-NetIPInterface']
    )
}

function Assert-FakeInjected([string]$Id, [string]$Label) {
    $state = Get-RouteFake
    Assert-True (@($state.InjectedFired) -contains $Id) "$Label`: expected injected failure was not reached"
}

function Get-SafeErrorText([string]$Text) {
    if ($null -eq $Text) {
        return ''
    }
    $safe = [regex]::Replace($Text, '\b(?:\d{1,3}\.){3}\d{1,3}\b', '<address>')
    $safe = $safe -replace '[\r\n\t]+', ' '
    if ($safe.Length -gt 220) {
        $safe = $safe.Substring(0, 220)
    }
    return $safe
}

function Get-ProductionLineFromErrorRecord($Record) {
    if ($null -eq $Record) {
        return 0
    }
    $exception = $Record.Exception
    while ($null -ne $exception) {
        if ($null -ne $exception.Data -and $exception.Data.Contains('ProductionLine')) {
            return [int]$exception.Data['ProductionLine']
        }
        $exception = $exception.InnerException
    }
    $stack = [string]$Record.ScriptStackTrace
    foreach ($line in ($stack -split "`r?`n")) {
        if ($line -match '^\s*at\s+(?<name>[^,]+),\s+[^:]*:\s*line\s+(?<line>\d+)') {
            if ($script:ProductionFunctionNames -contains $matches['name']) {
                return [int]$matches['line']
            }
        }
    }
    if (
        $null -ne $Record.InvocationInfo -and
        [string]::IsNullOrEmpty([string]$Record.InvocationInfo.ScriptName) -and
        [int]$Record.InvocationInfo.ScriptLineNumber -gt 0
    ) {
        return [int]$Record.InvocationInfo.ScriptLineNumber
    }
    return 0
}

function Assert-RouteError(
    [scriptblock]$Action,
    [string]$Expected,
    [string]$Label
) {
    $caught = $null
    try {
        $null = & $Action
    } catch {
        $caught = $_
    }
    if ($null -eq $caught) {
        throw "Assertion failed: $Label expected '$Expected' but operation succeeded"
    }
    $actual = [string]$caught.Exception.Message
    if ($actual -ne $Expected) {
        $line = Get-ProductionLineFromErrorRecord $caught
        $exception = New-Object System.Exception(
            "Assertion failed: $Label expected '$Expected' but got '$(Get-SafeErrorText $actual)'"
        )
        if ($line -gt 0) {
            $exception.Data['ProductionLine'] = $line
        }
        throw $exception
    }
}

function Invoke-TestRouteChange($Before, $After, [bool]$SameKey, $Card) {
    $change = @{
        before = $Before
        after = $After
        same_key = [bool]$SameKey
        card = $Card
    }
    Invoke-RouteChange $change
}

function Test-CaseStaticWhitelist {
    $prefix = @'
$DefaultDestination = '0.0.0.0/0'
$KnownErrors = @()
'@ + "`n"
    $cases = @(
        @{ Name = 'unknown network command'; Source = $prefix + "function Bad { Disable-NetAdapter -Name 'Example' }" },
        @{ Name = 'exit inside function'; Source = $prefix + 'function Bad { exit 0 }' },
        @{ Name = 'module import inside function'; Source = $prefix + "function Bad { Import-Module Example }" },
        @{ Name = 'dynamic command'; Source = $prefix + 'function Bad { & $command }' }
    )
    foreach ($case in $cases) {
        $caught = $null
        try {
            $null = ConvertTo-SafeRouteSource $case.Source
        } catch {
            $caught = $_
        }
        Assert-True ($null -ne $caught) "static whitelist accepted $($case.Name)"
    }
}

function Test-CaseOrdinaryAddDuplicateStale {
    Initialize-TwoEgress
    $route = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 1 $true $true 'Example A'
    $card = New-TestCard
    Invoke-TestRouteChange $null $route $false $card
    Assert-FakeStores 1 1 'ordinary add'
    $baseline = Read-RouteSnapshot

    Assert-RouteError {
        Invoke-TestRouteChange $null $route $false $card
    } 'duplicate' 'ordinary duplicate add'

    $stale = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 2 $true $true 'Example A'
    Assert-RouteError {
        Invoke-TestRouteChange $stale $null $false $card
    } 'stale' 'ordinary stale delete'

    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'ordinary rejected operations'
}

function Test-CaseOrdinarySameKeyRollbackAndLifetime {
    Initialize-TwoEgress
    $route = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 1 $true $true 'Example A'
    $card = New-TestCard
    Invoke-TestRouteChange $null $route $false $card
    $baseline = Read-RouteSnapshot

    Add-FakeFault 'ordinary-rollback' 'New-NetRoute' 'before' 2
    $changed = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 12 $true $true 'Example A'
    Assert-RouteError {
        Invoke-TestRouteChange $route $changed $true $card
    } 'writeError' 'ordinary failed same-key replace'
    Assert-FakeInjected 'ordinary-rollback' 'ordinary failed same-key replace'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'ordinary same-key rollback'

    $activeOnly = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 3 $false $true 'Example A'
    Invoke-TestRouteChange $route $activeOnly $true $card
    Assert-FakeStores 1 0 'ordinary persistent to active-only'

    $replacement = New-TestRoute '203.0.113.5/32' '192.0.2.1' 11 3 $false $true 'Example A'
    Invoke-TestRouteChange $activeOnly $replacement $false $card
    Assert-FakeStores 1 0 'ordinary replace destination'

    Invoke-TestRouteChange $replacement $null $false $card
    Assert-FakeStores 0 0 'ordinary delete'
}

function Test-CaseOrdinaryAddFailureNotSwallowed {
    Initialize-TwoEgress
    $route = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 1 $true $true 'Example A'
    $card = New-TestCard
    $baseline = Read-RouteSnapshot
    Add-FakeFault 'ordinary-add-fail' 'New-NetRoute' 'before' 1
    Assert-RouteError {
        Invoke-TestRouteChange $null $route $false $card
    } 'writeError' 'ordinary add failure propagation'
    Assert-FakeInjected 'ordinary-add-fail' 'ordinary add failure propagation'
    Assert-FakeStores 0 0 'ordinary add failure state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'ordinary add failure state'
}

function Test-CaseOrdinaryMidwayRemoveRollback {
    Initialize-TwoEgress
    Add-FakeStoredRoute '198.51.100.0/24' 11 '192.0.2.1' 1 3 'Example A'
    $route = New-TestRoute '198.51.100.0/24' '192.0.2.1' 11 1 $true $true 'Example A'
    $card = New-TestCard
    $baseline = Read-RouteSnapshot
    Add-FakeFault 'ordinary-remove-second' 'Remove-NetRoute' 'before' 2
    Assert-RouteError {
        Invoke-TestRouteChange $route $null $false $card
    } 'writeError' 'ordinary second-store removal failure'
    Assert-FakeInjected 'ordinary-remove-second' 'ordinary second-store removal failure'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'ordinary second-store removal rollback'
}

function Test-CaseDefaultAddPersistent {
    Initialize-TwoEgress
    $route = New-TestRoute
    $plan = New-TestPlan $null $route (New-TestCard) (New-TestInterface) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'default persistent add did not succeed'
    Assert-True $result.connected 'default persistent add did not report connectivity'
    Assert-FakeStores 1 1 'default persistent add'
    $snapshot = Read-RouteSnapshot
    Assert-SnapshotCounts $snapshot 1 2 2 'default persistent add'
    Assert-SnapshotHasRoute $snapshot $route 'default persistent add'
}

function Test-CaseDefaultAddActiveOnly {
    Initialize-TwoEgress
    $route = New-TestRoute -Keep $false
    $plan = New-TestPlan $null $route (New-TestCard) (New-TestInterface) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'default active-only add did not succeed'
    Assert-True $result.connected 'default active-only add did not report connectivity'
    Assert-FakeStores 1 0 'default active-only add'
    $snapshot = Read-RouteSnapshot
    Assert-SnapshotCounts $snapshot 1 2 2 'default active-only add'
    Assert-SnapshotHasRoute $snapshot $route 'default active-only add'
}

function Test-CaseDefaultEditSameKey {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $after = New-TestRoute -Metric 45
    $plan = New-TestPlan $before $after $null (New-TestInterface) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'default metric edit did not succeed'
    Assert-FakeStores 1 1 'default metric edit'
    Assert-SnapshotHasRoute (Read-RouteSnapshot) $after 'default metric edit'
}

function Test-CaseDefaultEditPersistentToActiveOnly {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $after = New-TestRoute -Keep $false
    $plan = New-TestPlan $before $after $null (New-TestInterface) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'default lifetime edit did not succeed'
    Assert-FakeStores 1 0 'default lifetime edit'
    Assert-SnapshotHasRoute (Read-RouteSnapshot) $after 'default lifetime edit'
}

function Test-CaseDefaultDeleteWithOtherEgress {
    Initialize-OneDefaultEgress
    Add-FakeStoredRoute '0.0.0.0/0' 12 '198.51.100.1' 30 3 'Example B'
    $before = New-TestRoute
    $other = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    $plan = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'default delete with alternate egress did not succeed'
    Assert-True $result.connected 'default delete with alternate egress lost connectivity'
    Assert-FakeStores 1 1 'default delete with alternate egress'
    Assert-SnapshotHasRoute (Read-RouteSnapshot) $other 'default delete with alternate egress'
}

function Test-CaseDefaultMultiEgressAdd {
    Initialize-OneDefaultEgress
    $routeB = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    $interfaceB = New-TestInterface 12 30
    $plan = New-TestPlan $null $routeB (New-TestCard 12 'Example B' '198.51.100.8' 24) $interfaceB 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'multi-egress add did not succeed'
    Assert-FakeStores 2 2 'multi-egress add'
    $snapshot = Read-RouteSnapshot
    Assert-SnapshotCounts $snapshot 2 2 2 'multi-egress add'
    Assert-SnapshotHasRoute $snapshot (New-TestRoute) 'multi-egress add original'
    Assert-SnapshotHasRoute $snapshot $routeB 'multi-egress add new'
}

function Test-CaseDefaultMoveEgress {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $after = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    $plan = New-TestPlan $before $after (New-TestCard 12 'Example B' '198.51.100.8' 24) (New-TestInterface 12 30) 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'egress move did not succeed'
    Assert-FakeStores 1 1 'egress move'
    $snapshot = Read-RouteSnapshot
    Assert-SnapshotCounts $snapshot 1 2 2 'egress move'
    Assert-SnapshotHasRoute $snapshot $after 'egress move'
}

function Test-CaseDefaultStaleSnapshots {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $plan = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    Set-FakeInterfaceState 11 31 $false $true 25
    $baseline = Read-RouteSnapshot
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'stale' 'stale interface snapshot'
    Assert-Equal (Get-TestWriteCount) 0 'stale interface snapshot wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'stale interface snapshot'

    Initialize-OneDefaultEgress
    Set-FakeStoredRouteMetric 11 21
    $baseline = Read-RouteSnapshot
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'stale' 'stale route snapshot'
    Assert-Equal (Get-TestWriteCount) 0 'stale route snapshot wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'stale route snapshot'
}

function Test-CaseDefaultDuplicateSnapshots {
    Initialize-TwoEgress
    Add-FakeStoredRoute '0.0.0.0/0' 11 '192.0.2.1' 20 3 'Example A'
    Add-FakeStoredRoute '0.0.0.0/0' 11 '192.0.2.1' 20 3 'Example A'
    $before = New-TestRoute
    $plan = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'duplicate' 'duplicate before snapshot'
    Assert-Equal (Get-TestWriteCount) 0 'duplicate before snapshot wrote state'

    Initialize-OneDefaultEgress
    $after = New-TestRoute -Metric 22
    $plan = New-TestPlan $null $after (New-TestCard) (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'duplicate' 'duplicate after route'
    Assert-Equal (Get-TestWriteCount) 0 'duplicate after route wrote state'
}

function Test-CaseDefaultProtectLastUsable {
    Initialize-OneDefaultEgress
    Add-FakeStoredRoute '0.0.0.0/0' 12 '198.51.100.1' 30 3 'Example B'
    Set-FakeInterfaceState 12 30 $false $false 30
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan (New-TestRoute) $null $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'protected' 'last usable egress protection'
    Assert-Equal (Get-TestWriteCount) 0 'last usable protection wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'last usable protection'
}

function Test-CaseDefaultAllowsWhenNotUsable {
    Initialize-OneDefaultEgress
    Set-FakeInterfaceState 11 25 $false $false 25
    $before = New-TestRoute
    $interface = New-TestInterface -Connected $false
    $plan = New-TestPlan $before $null $null $interface 'Unchanged'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'deleting already-unusable default route did not succeed'
    Assert-True (!$result.connected) 'deleting unusable route reported connectivity'
    Assert-FakeStores 0 0 'unusable route delete'
}

function Test-CaseDefaultZeroGateway {
    Initialize-TwoEgress
    Add-FakeStoredRoute '0.0.0.0/0' 11 '0.0.0.0' 20 3 'Example A'
    $before = New-TestRoute -Gateway '0.0.0.0'
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'protected' 'zero-gateway last egress protection'
    Assert-Equal (Get-TestWriteCount) 0 'zero-gateway protection wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'zero-gateway protection'

    Initialize-TwoEgress
    $after = New-TestRoute -Gateway '0.0.0.0'
    $plan = New-TestPlan $null $after (New-TestCard) (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'invalid' 'zero-gateway new route'
    Assert-Equal (Get-TestWriteCount) 0 'zero-gateway new route wrote state'
}

function Test-CaseDefaultDhcpProtection {
    Initialize-TwoEgress
    Add-FakeStoredRoute '0.0.0.0/0' 11 '192.0.2.1' 20 10004 'Example A'
    $before = New-TestRoute -Manual $false
    $baseline = Read-RouteSnapshot
    $edit = New-TestPlan $before (New-TestRoute -Metric 45) $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $edit
    } 'protected' 'DHCP route edit'
    $delete = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $delete
    } 'protected' 'DHCP route delete'
    Assert-Equal (Get-TestWriteCount) 0 'DHCP protection wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'DHCP protection'
}

function Test-CaseDefaultInconsistentStoreProtection {
    Initialize-TwoEgress
    Add-FakeActiveOnlyRoute '0.0.0.0/0' 11 '192.0.2.1' 20 3 'Example A'
    Add-FakePersistentOnlyRoute '0.0.0.0/0' 11 '192.0.2.1' 21 3 'Example A'
    $before = New-TestRoute -Manual $false
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan $before $null $null (New-TestInterface) 'Unchanged'
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'protected' 'inconsistent store route protection'
    Assert-Equal (Get-TestWriteCount) 0 'inconsistent store protection wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'inconsistent store protection'
}

function Test-CaseDefaultInvalidAndNoopPlans {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $interface = New-TestInterface
    $baseline = Read-RouteSnapshot

    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null $null $null $interface 'Unchanged')
    } 'invalid' 'empty default plan'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute '198.51.100.0/24') (New-TestCard) $interface 'Unchanged')
    } 'invalid' 'non-default destination'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before (New-TestRoute -Metric 10000) $null $interface 'Unchanged')
    } 'invalid' 'oversized route metric'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before (New-TestRoute -Manual $false) $null $interface 'Unchanged')
    } 'invalid' 'non-manual replacement route'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before (New-TestRoute -Metric 45) $null $interface ([pscustomobject]@{ Manual = 0 }))
    } 'invalid' 'zero interface metric'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before (New-TestRoute -Metric 45) $null $interface ([pscustomobject]@{ Manual = 10000 }))
    } 'invalid' 'oversized interface metric'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before $null (New-TestCard) $interface 'Unchanged')
    } 'invalid' 'adapter supplied for deletion'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before (New-TestRoute) $null $interface 'Unchanged')
    } 'invalid' 'fully unchanged plan'

    Initialize-TwoEgress
    Add-FakeStoredRoute '0.0.0.0/0' 11 '192.0.2.1' 20 3 'Example A'
    Set-FakeInterfaceState 11 25 $true $true 25
    $autoBaseline = Read-RouteSnapshot
    $autoInterface = New-TestInterface -Automatic $true
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $before $before $null $autoInterface 'Auto')
    } 'invalid' 'unchanged automatic interface'

    Assert-Equal (Get-TestWriteCount) 0 'invalid plans wrote state'
    Assert-SnapshotSame $autoBaseline (Read-RouteSnapshot) 'invalid plans changed original state'
}

function Test-CaseDefaultMetricBoundsAndRollback {
    Initialize-OneDefaultEgress
    $before = New-TestRoute
    $baseline = Read-RouteSnapshot

    $nullMetricValid = Test-RouteValidMetric $null
    Assert-True (!$nullMetricValid) 'null route metric was accepted'

    foreach ($metric in @(0, 9999)) {
        $after = New-TestRoute -Metric $metric
        $plan = New-TestPlan $before $after $null (New-TestInterface) 'Unchanged'

        $result = Invoke-DefaultApply $plan
        Assert-True $result.ok "default route metric $metric apply did not succeed"
        $snapshot = Read-RouteSnapshot
        Assert-SnapshotHasRoute $snapshot $after "default route metric $metric route"
        Assert-SnapshotHasInterface $snapshot (New-TestInterface) "default route metric $metric interface"

        $rollback = Invoke-DefaultRollback $plan
        Assert-True $rollback.ok "default route metric $metric rollback did not succeed"
        Assert-SnapshotSame $baseline (Read-RouteSnapshot) "default route metric $metric rollback"
    }

    foreach ($metric in @(1, 9999)) {
        $interface = New-TestInterface -Metric $metric
        $plan = New-TestPlan $before $before $null (New-TestInterface) ([pscustomobject]@{ Manual = $metric })

        $result = Invoke-DefaultApply $plan
        Assert-True $result.ok "default interface metric $metric apply did not succeed"
        Assert-SnapshotHasInterface (Read-RouteSnapshot) $interface "default interface metric $metric interface"

        $rollback = Invoke-DefaultRollback $plan
        Assert-True $rollback.ok "default interface metric $metric rollback did not succeed"
        Assert-SnapshotSame $baseline (Read-RouteSnapshot) "default interface metric $metric rollback"
    }
}

function Test-CaseDefaultAdapterFixedAddress {
    Initialize-TwoEgress
    $interface = New-TestInterface
    $card = New-TestCard
    $cardB = New-TestCard 12 'Example B' '198.51.100.8' 24
    $baseline = Read-RouteSnapshot

    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute) $null $interface 'Unchanged')
    } 'adapter' 'missing adapter proof'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute -Gateway '198.51.100.1') $card $interface 'Unchanged')
    } 'adapter' 'gateway outside adapter subnet'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute -Gateway '192.0.2.8') $card $interface 'Unchanged')
    } 'adapter' 'gateway equals fixed adapter address'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute -Gateway '192.0.2.0') $card $interface 'Unchanged')
    } 'adapter' 'gateway is network address'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute) (New-TestCard 11 'Example A' '192.0.2.9' 24) $interface 'Unchanged')
    } 'adapter' 'stale fixed adapter address'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute) $cardB $interface 'Unchanged')
    } 'adapter' 'card and route interface mismatch'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null (New-TestRoute) (New-TestCard 11 'Example A' '192.0.2.8' 0) $interface 'Unchanged')
    } 'adapter' 'invalid adapter prefix'
    $routeB = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    Assert-RouteError {
        Invoke-DefaultApply (New-TestPlan $null $routeB $cardB $interface 'Unchanged')
    } 'adapter' 'plan interface and route interface mismatch'

    Assert-Equal (Get-TestWriteCount) 0 'adapter validation wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'adapter validation changed fixed addresses'
}

function Test-CaseInterfaceManualApplyAndRollback {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $route = New-TestRoute
    $plan = New-TestPlan $route $route $null (New-TestInterface) ([pscustomobject]@{ Manual = 45 })
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'manual interface apply did not succeed'
    $appliedInterface = New-TestInterface -Metric 45
    Assert-SnapshotHasInterface (Read-RouteSnapshot) $appliedInterface 'manual interface apply'

    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'manual interface rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'manual interface rollback'
}

function Test-CaseInterfaceAutoApplyAndRollback {
    Initialize-OneDefaultEgress
    Set-FakeInterfaceState 11 45 $false $true 25
    $baseline = Read-RouteSnapshot
    $route = New-TestRoute
    $plan = New-TestPlan $route $route $null (New-TestInterface -Metric 45) 'Auto'
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'automatic interface apply did not succeed'
    Assert-SnapshotHasInterface (Read-RouteSnapshot) (New-TestInterface -Metric 25 -Automatic $true) 'automatic interface apply'

    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'automatic interface rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'automatic interface rollback'
}

function Test-CaseInterfaceAutoToManualSameMetric {
    Initialize-OneDefaultEgress
    Set-FakeInterfaceState 11 25 $true $true 25
    $baseline = Read-RouteSnapshot
    $route = New-TestRoute
    $plan = New-TestPlan $route $route $null (New-TestInterface -Metric 25 -Automatic $true) ([pscustomobject]@{ Manual = 25 })
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'automatic-to-manual same metric did not succeed'
    Assert-SnapshotHasInterface (Read-RouteSnapshot) (New-TestInterface -Metric 25 -Automatic $false) 'automatic-to-manual same metric'

    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'automatic-to-manual rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'automatic-to-manual rollback'
}

function Test-CaseRouteAndInterfaceApplyRollback {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $before = New-TestRoute
    $after = New-TestRoute -Metric 45
    $plan = New-TestPlan $before $after $null (New-TestInterface) ([pscustomobject]@{ Manual = 50 })
    $result = Invoke-DefaultApply $plan
    Assert-True $result.ok 'combined route and interface apply did not succeed'
    $applied = Read-RouteSnapshot
    Assert-SnapshotHasRoute $applied $after 'combined apply route'
    Assert-SnapshotHasInterface $applied (New-TestInterface -Metric 50) 'combined apply interface'

    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'combined route and interface rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'combined route and interface rollback'
}

function Test-CaseRollbackAddEditMove {
    Initialize-TwoEgress
    $route = New-TestRoute
    $interface = New-TestInterface
    $card = New-TestCard
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan $null $route $card $interface 'Unchanged'
    $null = Invoke-DefaultApply $plan
    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'route add rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'route add rollback'
    $writes = Get-TestWriteCount
    $rollbackAgain = Invoke-DefaultRollback $plan
    Assert-True $rollbackAgain.ok 'already restored rollback did not succeed'
    Assert-Equal (Get-TestWriteCount) $writes 'already restored rollback wrote state'

    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan (New-TestRoute) (New-TestRoute -Metric 45) $null (New-TestInterface) 'Unchanged'
    $null = Invoke-DefaultApply $plan
    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'route edit rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'route edit rollback'

    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $routeB = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    $plan = New-TestPlan (New-TestRoute) $routeB (New-TestCard 12 'Example B' '198.51.100.8' 24) (New-TestInterface 12 30) 'Unchanged'
    $null = Invoke-DefaultApply $plan
    $rollback = Invoke-DefaultRollback $plan
    Assert-True $rollback.ok 'route move rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'route move rollback'
}

function Test-CaseRollbackPartialAppliedStates {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $before = New-TestRoute
    $after = New-TestRoute -Metric 45
    $plan = New-TestPlan $before $after $null (New-TestInterface) ([pscustomobject]@{ Manual = 50 })
    Set-FakeStoredRouteMetric 11 45
    $result = Invoke-DefaultRollback $plan
    Assert-True $result.ok 'route-only applied state rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'route-only applied state rollback'

    Initialize-OneDefaultEgress
    Set-FakeInterfaceState 11 50 $false $true 25
    $result = Invoke-DefaultRollback $plan
    Assert-True $result.ok 'interface-only applied state rollback did not succeed'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'interface-only applied state rollback'
}

function Test-CaseRollbackRejectsUnknownState {
    Initialize-OneDefaultEgress
    $plan = New-TestPlan (New-TestRoute) (New-TestRoute -Metric 45) $null (New-TestInterface) 'Unchanged'
    Set-FakeStoredRouteMetric 11 99
    $baseline = Read-RouteSnapshot
    Assert-RouteError {
        Invoke-DefaultRollback $plan
    } 'rollbackError' 'unknown rollback state'
    Assert-Equal (Get-TestWriteCount) 0 'unknown rollback state wrote state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'unknown rollback state'
}

function Test-CaseDefaultAddFailureNotSwallowed {
    Initialize-TwoEgress
    $plan = New-TestPlan $null (New-TestRoute) (New-TestCard) (New-TestInterface) 'Unchanged'
    $baseline = Read-RouteSnapshot
    Add-FakeFault 'default-add-fail' 'New-NetRoute' 'before' 1
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'writeError' 'default add failure propagation'
    Assert-FakeInjected 'default-add-fail' 'default add failure propagation'
    Assert-FakeStores 0 0 'default add failure state'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'default add failure state'
}

function Test-CaseDefaultSameKeyAddFailureRestores {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan (New-TestRoute) (New-TestRoute -Metric 45) $null (New-TestInterface) 'Unchanged'
    Add-FakeFault 'default-same-key-fail' 'New-NetRoute' 'before' 1
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'writeError' 'default same-key add failure'
    Assert-FakeInjected 'default-same-key-fail' 'default same-key add failure'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'default same-key rollback'
}

function Test-CaseDefaultMoveRemoveFailureRestores {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $routeB = New-TestRoute '0.0.0.0/0' '198.51.100.1' 12 30 $true $true 'Example B'
    $plan = New-TestPlan (New-TestRoute) $routeB (New-TestCard 12 'Example B' '198.51.100.8' 24) (New-TestInterface 12 30) 'Unchanged'
    Add-FakeFault 'default-move-remove-fail' 'Remove-NetRoute' 'before' 1
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'writeError' 'default move removal failure'
    Assert-FakeInjected 'default-move-remove-fail' 'default move removal failure'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'default move removal rollback'
}

function Test-CaseDefaultSecondStoreRemoveFailure {
    Initialize-OneDefaultEgress
    Add-FakeStoredRoute '0.0.0.0/0' 12 '198.51.100.1' 30 3 'Example B'
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan (New-TestRoute) $null $null (New-TestInterface) 'Unchanged'
    Add-FakeFault 'default-remove-second-fail' 'Remove-NetRoute' 'before' 2
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'writeError' 'default second-store removal failure'
    Assert-FakeInjected 'default-remove-second-fail' 'default second-store removal failure'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'default second-store removal rollback'
}

function Test-CaseDefaultInterfaceFailureUndoesRoute {
    Initialize-OneDefaultEgress
    $baseline = Read-RouteSnapshot
    $plan = New-TestPlan (New-TestRoute) (New-TestRoute -Metric 45) $null (New-TestInterface) ([pscustomobject]@{ Manual = 50 })
    Add-FakeFault 'default-interface-fail' 'Set-NetIPInterface' 'before' 1
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'writeError' 'default interface failure propagation'
    Assert-FakeInjected 'default-interface-fail' 'default interface failure propagation'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'default interface failure rollback'
}

function Test-CaseDefaultRollbackFailureReported {
    Initialize-OneDefaultEgress
    $plan = New-TestPlan (New-TestRoute) (New-TestRoute -Metric 45) $null (New-TestInterface) ([pscustomobject]@{ Manual = 50 })
    Add-FakeFault 'default-interface-fail-for-rollback' 'Set-NetIPInterface' 'before' 1
    Add-FakeFault 'default-restore-before-fail' 'New-NetRoute' 'before' 2
    Assert-RouteError {
        Invoke-DefaultApply $plan
    } 'rollbackError' 'rollback failure propagation'
    Assert-FakeInjected 'default-interface-fail-for-rollback' 'rollback failure first step'
    Assert-FakeInjected 'default-restore-before-fail' 'rollback failure restore step'
}

function Test-CaseDefaultReadFailureMapsReadError {
    Initialize-OneDefaultEgress
    Add-FakeFault 'default-read-fail' 'Get-NetRoute' 'before' 1
    Assert-RouteError {
        Read-RouteSnapshot
    } 'readError' 'default snapshot read failure'
    Assert-FakeInjected 'default-read-fail' 'default snapshot read failure'
}

function Test-CaseFakeRejectsMissingAddressFamily {
    Initialize-TwoEgress
    $baseline = Read-RouteSnapshot
    $caught = $null
    try {
        Set-NetIPInterface -InterfaceIndex 11 -PolicyStore ActiveStore -AutomaticMetric Disabled -InterfaceMetric 40 -ErrorAction Stop
    } catch {
        $caught = $_
    }
    Assert-True ($null -ne $caught) 'fake accepted interface write without -AddressFamily'
    Assert-True ([string]$caught.Exception.Message -match 'AddressFamily IPv4') 'fake did not identify missing -AddressFamily IPv4'
    $state = Get-RouteFake
    Assert-Equal $state.ProtocolViolations.Count 1 'fake did not record the missing AddressFamily'
    Assert-SnapshotSame $baseline (Read-RouteSnapshot) 'fake mutated state before rejecting missing AddressFamily'
    $state.ProtocolViolations.Clear()
}

function Get-RouteTestCases {
    return @(
        @{ Name = 'static-whitelist-fails-closed'; Body = { Test-CaseStaticWhitelist } },
        @{ Name = 'fake-requires-address-family-ipv4'; Body = { Test-CaseFakeRejectsMissingAddressFamily } },
        @{ Name = 'ordinary-add-duplicate-stale'; Body = { Test-CaseOrdinaryAddDuplicateStale } },
        @{ Name = 'ordinary-add-failure-propagation'; Body = { Test-CaseOrdinaryAddFailureNotSwallowed } },
        @{ Name = 'ordinary-same-key-rollback-lifetime'; Body = { Test-CaseOrdinarySameKeyRollbackAndLifetime } },
        @{ Name = 'ordinary-midway-remove-rollback'; Body = { Test-CaseOrdinaryMidwayRemoveRollback } },
        @{ Name = 'default-add-persistent'; Body = { Test-CaseDefaultAddPersistent } },
        @{ Name = 'default-add-active-only'; Body = { Test-CaseDefaultAddActiveOnly } },
        @{ Name = 'default-edit-same-key'; Body = { Test-CaseDefaultEditSameKey } },
        @{ Name = 'default-edit-persistent-to-active-only'; Body = { Test-CaseDefaultEditPersistentToActiveOnly } },
        @{ Name = 'default-delete-with-other-egress'; Body = { Test-CaseDefaultDeleteWithOtherEgress } },
        @{ Name = 'default-multi-egress-add'; Body = { Test-CaseDefaultMultiEgressAdd } },
        @{ Name = 'default-move-egress'; Body = { Test-CaseDefaultMoveEgress } },
        @{ Name = 'default-stale-snapshots'; Body = { Test-CaseDefaultStaleSnapshots } },
        @{ Name = 'default-duplicate-snapshots'; Body = { Test-CaseDefaultDuplicateSnapshots } },
        @{ Name = 'default-protect-last-usable'; Body = { Test-CaseDefaultProtectLastUsable } },
        @{ Name = 'default-allow-when-not-usable'; Body = { Test-CaseDefaultAllowsWhenNotUsable } },
        @{ Name = 'default-zero-gateway'; Body = { Test-CaseDefaultZeroGateway } },
        @{ Name = 'default-dhcp-protection'; Body = { Test-CaseDefaultDhcpProtection } },
        @{ Name = 'default-inconsistent-store-protection'; Body = { Test-CaseDefaultInconsistentStoreProtection } },
        @{ Name = 'default-invalid-and-noop-plans'; Body = { Test-CaseDefaultInvalidAndNoopPlans } },
        @{ Name = 'default-metric-bounds-and-rollback'; Body = { Test-CaseDefaultMetricBoundsAndRollback } },
        @{ Name = 'default-adapter-fixed-address'; Body = { Test-CaseDefaultAdapterFixedAddress } },
        @{ Name = 'interface-manual-apply-rollback'; Body = { Test-CaseInterfaceManualApplyAndRollback } },
        @{ Name = 'interface-auto-apply-rollback'; Body = { Test-CaseInterfaceAutoApplyAndRollback } },
        @{ Name = 'interface-auto-to-manual-same-metric'; Body = { Test-CaseInterfaceAutoToManualSameMetric } },
        @{ Name = 'route-interface-combined-rollback'; Body = { Test-CaseRouteAndInterfaceApplyRollback } },
        @{ Name = 'rollback-add-edit-move'; Body = { Test-CaseRollbackAddEditMove } },
        @{ Name = 'rollback-partial-applied-states'; Body = { Test-CaseRollbackPartialAppliedStates } },
        @{ Name = 'rollback-unknown-state'; Body = { Test-CaseRollbackRejectsUnknownState } },
        @{ Name = 'default-add-failure-propagation'; Body = { Test-CaseDefaultAddFailureNotSwallowed } },
        @{ Name = 'default-same-key-add-rollback'; Body = { Test-CaseDefaultSameKeyAddFailureRestores } },
        @{ Name = 'default-move-remove-rollback'; Body = { Test-CaseDefaultMoveRemoveFailureRestores } },
        @{ Name = 'default-second-store-remove-rollback'; Body = { Test-CaseDefaultSecondStoreRemoveFailure } },
        @{ Name = 'default-interface-failure-undoes-route'; Body = { Test-CaseDefaultInterfaceFailureUndoesRoute } },
        @{ Name = 'default-rollback-failure-reported'; Body = { Test-CaseDefaultRollbackFailureReported } },
        @{ Name = 'default-read-failure-mapped'; Body = { Test-CaseDefaultReadFailureMapsReadError } }
    )
}

function Write-TestFailure($Failure) {
    $lineSuffix = ''
    if ([int]$Failure.Line -gt 0) {
        $lineSuffix = " | $($script:SourceName):$([int]$Failure.Line)"
    }
    Write-Output ("FAIL [{0}] {1}{2}" -f $Failure.Name, $Failure.Message, $lineSuffix)
}

$initFailure = $null
try {
    $routeContract = Initialize-RouteContract
    . $routeContract.Block
    $script:ProductionFunctionNames = @($routeContract.FunctionNames)
    $script:ProductionSourceHash = $routeContract.Hash
} catch {
    $initFailure = $_
}
if ($null -ne $initFailure) {
    Write-Output ("FAIL [route-source-contract] {0}" -f (Get-SafeErrorText $initFailure.Exception.Message))
    Write-Output 'REPRO: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-routes.ps1'
    throw 'Offline route contract load failed'
}

$cases = @(Get-RouteTestCases)
$failures = New-Object System.Collections.ArrayList
$passed = 0

foreach ($case in $cases) {
    $caught = $null
    try {
        & $case.Body
    } catch {
        $caught = $_
    }

    $violations = @()
    if ($null -ne $script:RouteFake) {
        $violations = @($script:RouteFake.ProtocolViolations)
    }
    if ($null -eq $caught -and $violations.Count -eq 0) {
        $passed++
        continue
    }

    $message = ''
    $line = 0
    if ($violations.Count -gt 0) {
        $first = $violations[0]
        $message = "Fake rejected invalid route I/O: $($first.Message)"
        $line = [int]$first.Line
        if ($null -ne $caught) {
            $message += " (observed: $(Get-SafeErrorText $caught.Exception.Message))"
        }
    } elseif ($null -ne $caught) {
        $line = Get-ProductionLineFromErrorRecord $caught
        $message = Get-SafeErrorText $caught.Exception.Message
    } else {
        $message = 'Unknown test failure'
    }

    $null = $failures.Add([pscustomobject]@{
        Name = [string]$case.Name
        Message = $message
        Line = $line
    })
}

$currentSource = Get-Content -LiteralPath $script:SourcePath -Encoding UTF8 -Raw
$currentHash = Get-SourceHash $currentSource
if ($currentHash -ne $script:ProductionSourceHash) {
    $null = $failures.Add([pscustomobject]@{
        Name = 'source-stability'
        Message = 'Production route script changed during the offline test run'
        Line = 0
    })
}

if ($failures.Count -eq 0) {
    Write-Output ("PASS: {0} isolated offline route cases" -f $passed)
    return
}

Write-Output ("FAIL: {0}/{1} isolated offline route cases failed" -f $failures.Count, $cases.Count)
foreach ($failure in $failures) {
    Write-TestFailure $failure
}
Write-Output 'REPRO: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-routes.ps1'
Write-Output 'REPRO: pwsh -NoProfile -File .\scripts\test-routes.ps1'
throw 'Offline route regression tests failed'

# Offline route contract tests. No elevation, module import, or network cmdlet execution.
$ErrorActionPreference = 'Stop'

$defaultTests = Join-Path $PSScriptRoot 'test-default-routes.ps1'
& $defaultTests

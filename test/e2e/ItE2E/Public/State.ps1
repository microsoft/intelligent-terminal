function Get-WtStateObject {
    [CmdletBinding()] param([Parameter(Mandatory, ValueFromPipeline)]$App)
    process {
        if (-not (Test-Path $App.StatePath)) { return $null }
        (Get-Content -LiteralPath $App.StatePath -Raw -Encoding utf8) | ConvertFrom-JsonC
    }
}

function Set-WtState {
    [CmdletBinding()]
    param([Parameter(Mandatory, ValueFromPipeline)]$App, [Parameter(Mandatory)][string]$Key, [Parameter(Mandatory)][AllowNull()]$Value)
    process {
        $obj = Get-WtStateObject -App $App
        if (-not $obj) { $obj = [pscustomobject]@{} }
        if ($obj.PSObject.Properties.Name -contains $Key) { $obj.$Key = $Value }
        else { $obj | Add-Member -NotePropertyName $Key -NotePropertyValue $Value -Force }
        $dir = Split-Path $App.StatePath -Parent
        if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
        Set-Content -LiteralPath $App.StatePath -Value ($obj | ConvertTo-Json -Depth 64) -Encoding utf8
        $App
    }
}

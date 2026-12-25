#Requires -Modules @{ ModuleName='Pester'; ModuleVersion='5.0.0' }
# No Terminal activation or provider. The final private registration must outlive Pester.
Describe 'Feature: packaged marketplace servicing' -Tag 'Feature' -Skip:($env:ITE2E_REGISTER_MARKETPLACE -cne '1') {
    BeforeAll {
        Import-Module "$PSScriptRoot\..\ItE2E\ItE2E.psd1" -Force
    }

    It 'MSIX update silently requests marketplace maintenance' {
        $ErrorActionPreference = 'Stop'
        $family = Get-ItTestPackage
        if ($family -cnotmatch '^(IntelligentTerminal\.Worktree\.[A-Za-z][A-Za-z0-9]{0,20})_rd9vj3e6a2mbr$') {
            throw 'Specify a fresh, explicit private Dev PFN.'
        }
        $name = $Matches[1]
        if ((Get-AppxPackage -Name $name) -or (Test-Path "$env:LOCALAPPDATA\Packages\$family")) {
            throw 'Refusing to reuse a registration or package data.'
        }
        $repo = (Resolve-Path $env:ITE2E_MARKETPLACE_SOURCE).Path
        $release = "$repo\bin\x64\Release"
        # The private layout below exercises Release binaries. Check the actual
        # shipping selections separately so that cannot mask a branding mismatch.
        $project = Join-Path $repo 'src\cascadia\CascadiaPackage\CascadiaPackage.wapproj'
        foreach ($brand in 'Dev','Preview','Canary','Release') {
            $result = & msbuild.exe $project /nologo /v:q /p:Platform=x64 /p:Configuration=Release `
                "/p:WindowsTerminalBranding=$brand" "/p:SolutionDir=$repo\" -getItem:AppxManifest
            if ($LASTEXITCODE) { throw "Cannot evaluate the $brand package manifest" }
            $selected = @((($result -join "`n") | ConvertFrom-Json).Items.AppxManifest)
            $selected.Count | Should -Be 1
            [xml]$manifestXml = Get-Content -LiteralPath $selected[0].FullPath -Raw
            if ($brand -eq 'Release') {
                $source = $manifestXml
            } else {
                $manifestXml.SelectNodes('//*[@EntryPoint="Microsoft.IntelligentTerminal.MarketplaceUpdateTask" or @ActivatableClassId="Microsoft.IntelligentTerminal.MarketplaceUpdateTask" or @GroupId="MarketplaceRefresh"]').Count | Should -Be 0
            }
        }
        $app = $source.Package.Applications.Application | Where-Object Id -CEQ 'App'
        $extensions = $app.Extensions.ChildNodes | Where-Object Category -In 'windows.updateTask','windows.fullTrustProcess'
        $server = $source.Package.Extensions.ChildNodes | Where-Object Category -EQ 'windows.activatableClass.inProcessServer'
        @($extensions).Count | Should -Be 2
        $server.InProcessServer.Path | Should -BeExactly 'WindowsTerminalShellExt.dll'
        ($extensions | Where-Object Category -EQ 'windows.fullTrustProcess').Executable | Should -BeExactly 'wtai.exe'

        $root = (New-Item -ItemType Directory -Path "$env:LOCALAPPDATA\ItE2E-Marketplace\$family").FullName
        # A wrong shim branch goes to the GUI sentinel, never a real Terminal.
        # A fresh install is quiet, B succeeds, and C simulates a failed worker.
        $code = @'
#include <windows.h>
#include <filesystem>
#include <string>
int record() {
    wchar_t image[32768]{};
    GetModuleFileNameW(nullptr, image, ARRAYSIZE(image));
    std::filesystem::path exe(image);
    auto dir = exe.parent_path();
    auto line = dir.filename().wstring() + L" " + exe.filename().wstring() +
        (GetConsoleWindow() ? L" console " : L" hidden ") + GetCommandLineW() + L"\r\n";
    auto file = CreateFileW((dir.parent_path()/L"calls.txt").c_str(), FILE_APPEND_DATA,
        FILE_SHARE_READ|FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    DWORD written{};
    if (!WriteFile(file, line.data(), static_cast<DWORD>(line.size()*2), &written, nullptr)) return 1;
    CloseHandle(file);
    return dir.filename() == L"C" ? 1 : 0;
}
int wmain() { return record(); }
int WINAPI wWinMain(HINSTANCE,HINSTANCE,PWSTR,int) { return record(); }
'@
        Set-Content "$root\recorder.cpp" $code
        Push-Location $root
        try {
            foreach ($target in 'console','windows') {
                cl.exe /nologo /MT /EHsc /std:c++17 recorder.cpp "/Fe$target.exe" /link "/subsystem:$target" | Out-Host
                if ($LASTEXITCODE) { throw "Cannot build $target recorder" }
            }
        } finally { Pop-Location }

        $versions = [ordered]@{ A='1.0.0.0'; B='1.1.0.0'; C='1.2.0.0' }
        foreach ($variant in $versions.Keys) {
            $version = $versions[$variant]
            $dir = (New-Item -ItemType Directory "$root\$variant").FullName
            Copy-Item "$root\console.exe" "$dir\wta.exe"
            Copy-Item "$root\windows.exe" "$dir\WindowsTerminal.exe"
            Copy-Item "$release\wt.exe" "$dir\wtai.exe"
            Copy-Item "$release\WindowsTerminalShellExt\WindowsTerminalShellExt.dll" $dir
            (Get-FileHash "$dir\wtai.exe").Hash | Should -Be $env:ITE2E_EXPECTED_SHIM_SHA256
            (Get-FileHash "$dir\WindowsTerminalShellExt.dll").Hash | Should -Be $env:ITE2E_EXPECTED_SHELLEXT_SHA256
            foreach ($logo in 'StoreLogo','Square150x150Logo','Square44x44Logo') {
                Copy-Item "$repo\res\terminal\images-Dev\$logo.scale-100.png" "$dir\$logo.png"
            }
            # Include the same declarations on fresh install: only the upgrade should fire.
            $manifest = @"
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
 xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
 xmlns:desktop="http://schemas.microsoft.com/appx/manifest/desktop/windows10"
 xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
 IgnorableNamespaces="uap desktop rescap">
 <Identity Name="$name" Publisher="CN=Intelligent Terminal Dev" Version="$version" ProcessorArchitecture="x64"/>
 <Properties><DisplayName>Maintenance test</DisplayName><PublisherDisplayName>Test</PublisherDisplayName><Logo>StoreLogo.png</Logo></Properties>
 <Dependencies><TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.19041.0" MaxVersionTested="10.0.26100.0"/></Dependencies>
 <Resources><Resource Language="en-US"/></Resources>
 <Applications><Application Id="App" Executable="WindowsTerminal.exe" EntryPoint="Windows.FullTrustApplication">
  <uap:VisualElements AppListEntry="none" DisplayName="Maintenance test" Description="Test" BackgroundColor="transparent"
   Square150x150Logo="Square150x150Logo.png" Square44x44Logo="Square44x44Logo.png"/>
  <Extensions>$($extensions.OuterXml -join '')</Extensions>
 </Application></Applications>
 <Extensions>$($server.OuterXml)</Extensions>
 <Capabilities><rescap:Capability Name="runFullTrust"/></Capabilities>
</Package>
"@
            Set-Content "$dir\AppxManifest.xml" $manifest -Encoding utf8
            Add-AppxPackage -Register "$dir\AppxManifest.xml"
            $installed = Get-AppxPackage -Name $name
            $installed.PackageFamilyName | Should -BeExactly $family
            $installed.InstallLocation | Should -Be $dir
            $installed.Version.ToString() | Should -Be $version
            $installed.Status.ToString() | Should -Be 'Ok'
            if ($variant -ne 'A') {
                $deadline = [datetime]::UtcNow.AddSeconds(60)
                do {
                    $calls = @(Get-Content "$root\calls.txt" -Encoding Unicode -ErrorAction SilentlyContinue)
                    if ($calls -ccontains "$variant wta.exe hidden wta.exe hooks refresh-marketplaces") { break }
                    Start-Sleep -Milliseconds 200
                } while ([datetime]::UtcNow -lt $deadline)
            }
            Start-Sleep -Seconds 5
            if ($variant -eq 'A') { Test-Path "$root\calls.txt" | Should -BeFalse }
            $after = Get-AppxPackage -Name $name
            $after.Version.ToString() | Should -Be $version
            $after.Status.ToString() | Should -Be 'Ok'
        }
        $calls = @(Get-Content "$root\calls.txt" -Encoding Unicode)
        $calls.Count | Should -Be 2
        $calls[0] | Should -BeExactly 'B wta.exe hidden wta.exe hooks refresh-marketplaces'
        $calls[1] | Should -BeExactly 'C wta.exe hidden wta.exe hooks refresh-marketplaces'
    }
}

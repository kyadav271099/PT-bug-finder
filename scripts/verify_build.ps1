#Requires -Version 5.1
<#
  PT bug finder — Complete Verification, Integration Test, 16 KB Alignment Audit
  & Android 17 Compatibility Check Suite (Windows PowerShell)
#>
$ErrorActionPreference = "Stop"

$RootDir   = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$RustDir   = Join-Path $RootDir "app\src\main\rust"
$JniOutDir = Join-Path $RootDir "app\src\main\jniLibs"
$ApkDir    = Join-Path $RootDir "app\build\outputs\apk\release"
$MinApi    = 28
$NdkVer    = "30.0.16248370"

Write-Host "=== [1/6] Locating Android SDK, NDK r30, and build-tools ===" -ForegroundColor Cyan
$SdkDir = if ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } elseif ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "" }
if (-not $SdkDir -or -not (Test-Path $SdkDir)) {
    throw "Set ANDROID_SDK_ROOT (or ANDROID_HOME) to your Android SDK path."
}

$NdkDir = if ($env:ANDROID_NDK_HOME) { $env:ANDROID_NDK_HOME }
          elseif ($env:NDK_HOME) { $env:NDK_HOME }
          else { Join-Path $SdkDir "ndk\$NdkVer" }
if (-not (Test-Path $NdkDir)) {
    throw "NDK directory not found at '$NdkDir'. Install NDK $NdkVer."
}

$LlvmBin = Join-Path $NdkDir "toolchains\llvm\prebuilt\windows-x86_64\bin"
$Objdump = Join-Path $LlvmBin "llvm-objdump.exe"
$Readelf = Join-Path $LlvmBin "llvm-readelf.exe"
if (-not (Test-Path $Objdump) -or -not (Test-Path $Readelf)) {
    throw "Missing llvm-objdump.exe / llvm-readelf.exe in '$LlvmBin'."
}

$ZipAlignCandidate = Get-ChildItem -Path (Join-Path $SdkDir "build-tools") -Filter "zipalign.exe" -Recurse -ErrorAction SilentlyContinue |
    Sort-Object FullName | Select-Object -Last 1
if (-not $ZipAlignCandidate) {
    throw "zipalign.exe not found under '$SdkDir\build-tools'."
}
$ZipAlign = $ZipAlignCandidate.FullName

$env:ANDROID_NDK_HOME = $NdkDir
$env:NDK_HOME = $NdkDir
Write-Host "  SDK:      $SdkDir"
Write-Host "  NDK:      $NdkDir"
Write-Host "  zipalign: $ZipAlign"

Write-Host "=== [2/6] Rust release tests, strict clippy, and cargo-ndk cross-build ===" -ForegroundColor Cyan
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "'cargo' is not installed or not in PATH."
}
if (-not (Get-Command cargo-ndk -ErrorAction SilentlyContinue)) {
    throw "'cargo-ndk' is not installed. Run: cargo install cargo-ndk"
}

Push-Location $RustDir
try {
    & cargo test --release
    if ($LASTEXITCODE -ne 0) { throw "cargo test --release failed (exit $LASTEXITCODE)." }

    & cargo clippy --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw "cargo clippy failed (exit $LASTEXITCODE)." }

    & cargo ndk -t arm64-v8a -t x86_64 --platform $MinApi -o $JniOutDir build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo ndk build failed (exit $LASTEXITCODE)." }
} finally {
    Pop-Location
}

Write-Host "=== [3/6] Building Release APK (AGP 9.5.3 / API 37 / glslc SPIR-V / R8 full mode) ===" -ForegroundColor Cyan
Push-Location $RootDir
try {
    & .\gradlew.bat assembleRelease --stacktrace
    if ($LASTEXITCODE -ne 0) { throw "gradlew.bat assembleRelease failed (exit $LASTEXITCODE)." }
} finally {
    Pop-Location
}

$ApkFile = Get-ChildItem -Path $ApkDir -Filter "*.apk" | Sort-Object Name | Select-Object -First 1
if (-not $ApkFile) {
    throw "No release APK found under '$ApkDir'."
}
$ApkPath = $ApkFile.FullName
Write-Host "  APK: $ApkPath"

Write-Host "=== [4/6] Auditing APK jniLibs compression (must be uncompressed / Stored) ===" -ForegroundColor Cyan
Add-Type -AssemblyName System.IO.Compression.FileSystem
$TempAudit = Join-Path ([System.IO.Path]::GetTempPath()) ("ptbf_audit_" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempAudit | Out-Null

try {
    $Zip = [System.IO.Compression.ZipFile]::OpenRead($ApkPath)
    try {
        $SoEntries = $Zip.Entries | Where-Object { $_.FullName -like "lib/*.so" }
        if (-not $SoEntries -or $SoEntries.Count -eq 0) {
            throw "APK contains zero native .so libraries!"
        }

        $Required = @("libptbugfinder_rust.so", "libptbugfinder_cpp.so", "libc++_shared.so")
        $FoundNames = $SoEntries | ForEach-Object { [System.IO.Path]::GetFileName($_.FullName) } | Select-Object -Unique
        foreach ($Req in $Required) {
            if ($FoundNames -notcontains $Req) {
                throw "Missing required native library '$Req' inside APK!"
            }
        }

        foreach ($Entry in $SoEntries) {
            # In ZIP specification, uncompressed entries satisfy CompressedLength == Length (Store method 0).
            if ($Entry.CompressedLength -ne $Entry.Length) {
                throw "$($Entry.FullName) is compressed (compressed=$($Entry.CompressedLength), raw=$($Entry.Length)); must be stored uncompressed for 16 KB page-size direct mapping!"
            }
            $Dest = Join-Path $TempAudit ($Entry.FullName -replace "/", "\")
            $Parent = Split-Path -Parent $Dest
            if (-not (Test-Path $Parent)) { New-Item -ItemType Directory -Path $Parent | Out-Null }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, $Dest, $true)
            Write-Host "  OK [STORED] $($Entry.FullName) ($($Entry.Length) bytes)"
        }
    } finally {
        $Zip.Dispose()
    }

    Write-Host "=== [5/6] Auditing 16 KB ELF LOAD alignment & forbidden shared-library deps ===" -ForegroundColor Cyan
    $ForbiddenRegex = "libGLESv3\.so|libGLESv2\.so|libGLESv1_CM\.so|libEGL\.so|libssl\.so|libcrypto\.so|libvulkan\.so"
    $ExtractedSos = Get-ChildItem -Path (Join-Path $TempAudit "lib") -Filter "*.so" -Recurse | Sort-Object FullName

    foreach ($So in $ExtractedSos) {
        $Rel = $So.FullName.Substring($TempAudit.Length + 1)

        $Phdrs = & $Objdump -p $So.FullName
        if ($LASTEXITCODE -ne 0) { throw "llvm-objdump failed on $Rel" }
        $LoadLines = $Phdrs | Where-Object { $_ -match "^\s*LOAD\s+" }
        if (-not $LoadLines) { throw "No LOAD segments found in $Rel" }

        foreach ($Line in $LoadLines) {
            if ($Line -match "align\s+2\*\*(\d+)") {
                $Exp = [int]$Matches[1]
                if ($Exp -lt 14) {
                    throw "16 KB alignment failure in $Rel — found 'align 2**$Exp' (< 2**14): $Line"
                }
            } else {
                throw "Could not parse LOAD segment alignment in ${Rel}: $Line"
            }
        }
        Write-Host "  OK [16 KB ALIGN] $Rel"

        $Dyn = & $Readelf -d $So.FullName
        if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on $Rel" }
        $BadDeps = $Dyn | Where-Object { $_ -match "\(NEEDED\)" -and $_ -match $ForbiddenRegex }
        if ($BadDeps) {
            throw "Forbidden legacy/static dependency detected in ${Rel}:`n$($BadDeps -join "`n")"
        }
        Write-Host "  OK [DEPS CLEAN]  $Rel (no GLES/EGL/OpenSSL/static libvulkan)"
    }

    Write-Host "=== [6/6] Verifying APK 16 KB ZIP alignment via zipalign ===" -ForegroundColor Cyan
    & $ZipAlign -v -c -P 16 4 $ApkPath | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "zipalign -v -c -P 16 4 failed on '$ApkPath' (exit $LASTEXITCODE)."
    }
    Write-Host "  OK [ZIPALIGN -P 16 4] $ApkPath"
} finally {
    if (Test-Path $TempAudit) { Remove-Item -Recurse -Force $TempAudit }
}

Write-Host @"

===========================================================================
PASS: All Rust tests, clippy, R8 release, 16 KB ELF/APK & dep audits passed!

Ready-to-run ADB Android 17 device verification commands:
  1) Verify device page size (expect 4096 or 16384):
     adb shell getconf PAGE_SIZE

  2) Check Android 17 per-app memory limiter status:
     adb shell am memory-limiter status

  3) Capture a real 10s .perfetto-trace of any target Android app:
     @'
     buffers { size_kb: 65536 fill_policy: RING_BUFFER }
     duration_ms: 10000
     data_sources { config { name: "linux.ftrace" ftrace_config {
       ftrace_events: "sched/sched_switch"
       ftrace_events: "sched/sched_waking"
       ftrace_events: "binder/binder_transaction"
       ftrace_events: "binder/binder_transaction_received"
       ftrace_events: "kmem/rss_stat"
       atrace_categories: "gfx" "view" "wm" "am" "dalvik" "binder_driver" "memory"
       atrace_apps: "*"
     } } }
     data_sources { config { name: "android.surfaceflinger.frametimeline" } }
     data_sources { config { name: "android.log" android_log_config { log_ids: LID_DEFAULT log_ids: LID_CRASH } } }
     data_sources { config { name: "linux.process_stats" process_stats_config { scan_all_processes_on_start: true } } }
     '@ | adb shell perfetto --txt -c - -o /data/misc/perfetto-traces/app_bug.perfetto-trace

  4) Pull the trace and open it directly in PT bug finder:
     adb pull /data/misc/perfetto-traces/app_bug.perfetto-trace .
     adb push app_bug.perfetto-trace /sdcard/Download/app_bug.perfetto-trace
     adb shell am start -a android.intent.action.VIEW -d "file:///sdcard/Download/app_bug.perfetto-trace" -t "application/octet-stream" -n com.perfetto.ptbugfinder/.MainActivity
===========================================================================
"@ -ForegroundColor Green

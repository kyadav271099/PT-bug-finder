import java.io.File
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputDirectory
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

/**
 * Configuration-cache-safe Gradle task invoking `cargo ndk` across Windows (PowerShell/cmd)
 * and POSIX hosts (Linux/macOS) to compile `libptbugfinder_rust.so` for every target ABI.
 */
abstract class CargoNdkBuildTask @Inject constructor(
    private val execOperations: ExecOperations,
) : DefaultTask() {

    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val rustProjectDir: DirectoryProperty

    @get:OutputDirectory
    abstract val jniLibsOutputDir: DirectoryProperty

    @get:Input
    abstract val targetAbis: ListProperty<String>

    @get:Input
    abstract val minApiLevel: Property<Int>

    @get:Input
    abstract val releaseBuild: Property<Boolean>

    @get:Input
    abstract val ndkDirPath: Property<String>

    @TaskAction
    fun buildRustNativeLibs() {
        val isWindows = System.getProperty("os.name").lowercase().contains("win")
        val cargoExecutable = resolveCargoExecutable(isWindows)
        val ndkDir = File(ndkDirPath.get())
        if (!ndkDir.isDirectory) {
            throw GradleException(
                "Android NDK directory not found at '${ndkDir.absolutePath}'. " +
                    "Install NDK r30 LTS (30.0.16248370) via SDK Manager."
            )
        }

        val outDir = jniLibsOutputDir.get().asFile
        outDir.mkdirs()

        val args = buildList {
            add("ndk")
            targetAbis.get().forEach { abi ->
                add("-t")
                add(abi)
            }
            add("--platform")
            add(minApiLevel.get().toString())
            add("-o")
            add(outDir.absolutePath)
            add("build")
            if (releaseBuild.get()) {
                add("--release")
            }
        }

        execOperations.exec {
            workingDir = rustProjectDir.get().asFile
            executable = cargoExecutable
            setArgs(args)
            environment("ANDROID_NDK_HOME", ndkDir.absolutePath)
            environment("NDK_HOME", ndkDir.absolutePath)
            environment("CARGO_TERM_COLOR", "never")
            if (isWindows) {
                val userHome = System.getProperty("user.home")
                val cargoBin = File(userHome, ".cargo\\bin").absolutePath
                val currentPath = System.getenv("PATH") ?: ""
                if (!currentPath.contains(cargoBin, ignoreCase = true)) {
                    environment("PATH", "$cargoBin;$currentPath")
                }
            }
        }
    }

    private fun resolveCargoExecutable(isWindows: Boolean): String {
        val binaryName = if (isWindows) "cargo.exe" else "cargo"
        val userHome = System.getProperty("user.home")
        val candidates = buildList {
            System.getenv("CARGO_HOME")?.let { add(File(it, "bin/$binaryName")) }
            add(File(userHome, ".cargo/bin/$binaryName"))
            if (!isWindows) {
                add(File("/usr/local/bin/$binaryName"))
                add(File("/opt/homebrew/bin/$binaryName"))
            }
        }
        return candidates.firstOrNull { it.isFile && it.canExecute() }?.absolutePath ?: binaryName
    }
}

android {
    namespace = "com.perfetto.ptbugfinder"
    compileSdk { version = release(37) { minorApiLevel = 0 } }
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.perfetto.ptbugfinder"
        minSdk = 28
        targetSdk = 37
        versionCode = 1
        versionName = "1.0.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"

        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }

        externalNativeBuild {
            cmake {
                arguments += listOf(
                    "-DANDROID_STL=c++_shared",
                    "-DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON",
                    "-DANDROID_PLATFORM=android-28",
                )
                cppFlags += listOf(
                    "-std=c++20",
                    "-fexceptions",
                    "-frtti",
                )
            }
        }
    }

    // Do not remove or modify these signingConfigs. They are necessary for building, installing,
    // and updating Android apps in AI Studio.
    signingConfigs {
        create("release") {
            val keystorePath = System.getenv("KEYSTORE_PATH") ?: "${rootDir}/my-upload-key.jks"
            storeFile = file(keystorePath)
            storePassword = System.getenv("STORE_PASSWORD")
            keyAlias = "upload"
            keyPassword = System.getenv("KEY_PASSWORD")
        }
        create("debugConfig") {
            storeFile = file("${rootDir}/debug.keystore")
            storePassword = "android"
            keyAlias = "androiddebugkey"
            keyPassword = "android"
        }
    }

    buildTypes {
        release {
            isCrunchPngs = false
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
            externalNativeBuild {
                cmake {
                    arguments += listOf("-DCMAKE_BUILD_TYPE=Release")
                    cppFlags += listOf(
                        "-O3",
                        "-flto",
                        "-fvisibility=hidden",
                        "-ffunction-sections",
                        "-fdata-sections",
                        "-DNDEBUG",
                    )
                }
            }
            // Do not remove or modify this signingConfig assignment. It is necessary for Android apps in
            // AI Studio.
            signingConfig = signingConfigs.getByName("release")
        }
        debug {
            isMinifyEnabled = false
            externalNativeBuild {
                cmake {
                    arguments += listOf("-DCMAKE_BUILD_TYPE=Debug")
                    cppFlags += listOf("-O1", "-g")
                }
            }
            // Do not remove or modify this signingConfig assignment. It is necessary for Android apps in
            // AI Studio.
            signingConfig = signingConfigs.getByName("debugConfig")
        }
    }

    externalNativeBuild {
        cmake {
            path = file("src/main/cpp/CMakeLists.txt")
        }
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    testOptions {
        unitTests {
            isIncludeAndroidResources = true
        }
    }

    dependenciesInfo {
        includeInApk = false
        includeInBundle = true
    }
}

val rustSourceDir = layout.projectDirectory.dir("src/main/rust")
val rustJniLibsDir = layout.projectDirectory.dir("src/main/jniLibs")
val resolvedNdkDir = providers.provider {
    val fromEnv = System.getenv("ANDROID_NDK_HOME") ?: System.getenv("NDK_HOME")
    if (!fromEnv.isNullOrBlank()) {
        fromEnv
    } else {
        val sdkRoot = System.getenv("ANDROID_SDK_ROOT") ?: System.getenv("ANDROID_HOME") ?: ""
        File(sdkRoot, "ndk/${android.ndkVersion}").absolutePath
    }
}

val buildRustDebug = tasks.register<CargoNdkBuildTask>("buildRustDebug") {
    group = "build"
    description = "Builds libptbugfinder_rust.so (debug profile) via cargo-ndk for arm64-v8a and x86_64."
    rustProjectDir.set(rustSourceDir)
    jniLibsOutputDir.set(rustJniLibsDir)
    targetAbis.set(listOf("arm64-v8a", "x86_64"))
    minApiLevel.set(28)
    releaseBuild.set(false)
    ndkDirPath.set(resolvedNdkDir)
}

val buildRustRelease = tasks.register<CargoNdkBuildTask>("buildRustRelease") {
    group = "build"
    description = "Builds libptbugfinder_rust.so (release profile) via cargo-ndk for arm64-v8a and x86_64."
    rustProjectDir.set(rustSourceDir)
    jniLibsOutputDir.set(rustJniLibsDir)
    targetAbis.set(listOf("arm64-v8a", "x86_64"))
    minApiLevel.set(28)
    releaseBuild.set(true)
    ndkDirPath.set(resolvedNdkDir)
}

tasks.matching { it.name == "mergeDebugJniLibFolders" }.configureEach {
    dependsOn(buildRustDebug)
}

tasks.matching { it.name == "mergeReleaseJniLibFolders" }.configureEach {
    dependsOn(buildRustRelease)
}

dependencies {
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.graphics)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.material.icons.core)
    implementation(libs.androidx.compose.material3.adaptive)
    implementation(libs.androidx.compose.material3.adaptive.layout)
    implementation(libs.androidx.compose.material3.adaptive.navigation)
    implementation(libs.androidx.profileinstaller)

    debugImplementation(libs.androidx.compose.ui.tooling)

    testImplementation(libs.junit)
    testImplementation(libs.androidx.junit)
    testImplementation(libs.androidx.core)
    testImplementation(libs.robolectric)
    testImplementation(libs.kotlinx.coroutines.test)
}

import java.nio.file.Files
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val localProps = Properties()
val localPropsFile = rootProject.file("local.properties")
if (localPropsFile.exists()) {
    localPropsFile.inputStream().use { localProps.load(it) }
}

val sdkDir = File(
    localProps.getProperty("sdk.dir")
        ?: System.getenv("ANDROID_HOME")
        ?: throw GradleException("Missing sdk.dir in local.properties and ANDROID_HOME env")
)

val repoRoot = rootProject.projectDir.parentFile

// 本地打包、成品校验、GitHub 发布共用同一个版本解析器，避免重装时倒退版本。
val (minaVersion, minaCode) = providers.exec {
    workingDir(repoRoot)
    commandLine("python3", "scripts/release-metadata.py", "version")
}.standardOutput.asText.get().trim().split(" ")
for ((key, expected) in mapOf("versionName" to minaVersion, "versionCode" to minaCode)) {
    val supplied = project.findProperty(key)?.toString()
    require(supplied == null || supplied == expected) { "$key 必须与 Cargo.toml 一致：$expected" }
}

// 默认带演示；-Pdemo=false 让宿主脱离演示独立构建（传给 Cargo 的 --no-default-features）。
val demo = when (project.findProperty("demo")?.toString()) {
    null, "true" -> true
    "false" -> false
    else -> throw GradleException("Gradle 属性 demo 只能是 true 或 false")
}

// wry 的 build.rs 把 Kotlin 生成到这里；该目录受 .gitignore 忽略（/android/app/build/）。
val wryKotlinDir = layout.buildDirectory.dir("generated/wry/kotlin")

// Cargo 自己做增量检查；wry 的 build.rs 为每个生成的 Kotlin 发出 rerun-if-changed，
// 因此 Gradle clean 删除 build/ 后，下次构建会重新生成，输出目录必须先存在。
val buildRust = tasks.register("buildRust") {
    doLast {
        val ndkDir = System.getenv("ANDROID_NDK_HOME")?.let { File(it) }
            ?: File(sdkDir, "ndk/30.0.16248370")

        val hostTag = when {
            System.getProperty("os.name").lowercase().contains("mac") -> "darwin-x86_64"
            else -> "linux-x86_64"
        }
        val llvmBin = File(ndkDir, "toolchains/llvm/prebuilt/$hostTag/bin")
        val clang = File(llvmBin, "aarch64-linux-android26-clang")
        val clangxx = File(llvmBin, "aarch64-linux-android26-clang++")
        val llvmAr = File(llvmBin, "llvm-ar")
        for (tool in listOf(clang, clangxx, llvmAr)) {
            if (!tool.exists()) {
                throw GradleException("Missing NDK tool: ${tool.absolutePath}")
            }
        }

        // wry 的 build.rs 会把 WryActivity 等 Kotlin 源文件写到该目录
        val kotlinOutDir = wryKotlinDir.get().asFile
        kotlinOutDir.mkdirs()

        val cargoBin = System.getenv("CARGO_HOME")?.let { File(it, "bin/cargo").takeIf { f -> f.exists() }?.absolutePath }
            ?: run {
                val homeCargo = File(System.getenv("HOME") ?: "/root", ".cargo/bin/cargo")
                if (homeCargo.exists()) homeCargo.absolutePath else "cargo"
            }

        println("mina buildRust: cross-compiling libmain.so (arm64-v8a, demo=$demo)")
        val cargoArgs = buildList {
            addAll(listOf("build", "--locked", "--release", "--lib", "--target", "aarch64-linux-android"))
            if (!demo) add("--no-default-features")
        }
        val pb = ProcessBuilder(listOf(cargoBin) + cargoArgs)
        pb.directory(repoRoot)
        pb.redirectErrorStream(true)

        val env = pb.environment()
        env["CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"] = clang.absolutePath
        env["CC_aarch64_linux_android"] = clang.absolutePath
        env["CXX_aarch64_linux_android"] = clangxx.absolutePath
        env["AR_aarch64_linux_android"] = llvmAr.absolutePath
        env["CC"] = clang.absolutePath
        env["CXX"] = clangxx.absolutePath
        env["AR"] = llvmAr.absolutePath
        env["CLANG_PATH"] = clang.absolutePath
        env["ANDROID_HOME"] = sdkDir.absolutePath
        env["ANDROID_NDK_HOME"] = ndkDir.absolutePath
        env["ANDROID_NDK_ROOT"] = ndkDir.absolutePath
        env["ANDROID_NATIVE_API_LEVEL"] = "26"
        env["WRY_ANDROID_PACKAGE"] = "dev.dioxus.main"
        env["WRY_ANDROID_LIBRARY"] = "main"
        env["WRY_ANDROID_KOTLIN_FILES_OUT_DIR"] = kotlinOutDir.absolutePath

        val cargoHomeBin = File(System.getenv("CARGO_HOME") ?: "${System.getenv("HOME")}/.cargo", "bin").absolutePath
        val currentPath = env["PATH"] ?: ""
        env["PATH"] = "$cargoHomeBin:$currentPath"

        val process = pb.start()
        process.inputStream.bufferedReader().use { reader ->
            reader.forEachLine { line -> println(line) }
        }
        val exitCode = process.waitFor()
        if (exitCode != 0) {
            throw GradleException("Rust cross-compilation failed with exit code $exitCode")
        }

        check(File(kotlinOutDir, "WryActivity.kt").isFile) { "wry 未生成 WryActivity.kt，请检查 Cargo 构建日志" }
        val targetRoot = repoRoot.resolve(System.getenv("CARGO_TARGET_DIR") ?: "target")
        val builtSo = File(targetRoot, "aarch64-linux-android/release/libmain.so")
        if (!builtSo.exists()) {
            throw GradleException("Expected Rust shared library not found: ${builtSo.absolutePath}")
        }
        val outDir = File(layout.buildDirectory.get().asFile, "rust-jnilibs/arm64-v8a")
        outDir.mkdirs()
        val destination = File(outDir, "libmain.so")
        if (!destination.isFile || Files.mismatch(builtSo.toPath(), destination.toPath()) != -1L) {
            builtSo.copyTo(destination, overwrite = true)
        }
    }
}

val keystoreProps = Properties()
val keystorePropsFile = rootProject.file("keystore.properties")
val hasKeystore = keystorePropsFile.exists()
if (hasKeystore) {
    keystorePropsFile.inputStream().use { keystoreProps.load(it) }
}

android {
    namespace = "com.jerry.mina"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.jerry.mina"
        minSdk = 26
        targetSdk = 34
        versionCode = minaCode.toInt()
        versionName = minaVersion

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    sourceSets {
        named("main") {
            java.srcDirs("src/main/kotlin", wryKotlinDir.get().asFile.absolutePath)
            jniLibs.srcDirs(layout.buildDirectory.dir("rust-jnilibs").get().asFile.absolutePath)
        }
    }

    signingConfigs {
        if (hasKeystore) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
        }
        release {
            isMinifyEnabled = false
            if (hasKeystore) {
                signingConfig = signingConfigs.getByName("release")
            }
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        buildConfig = true
    }
}

tasks.named("preBuild") {
    dependsOn(buildRust)
}

dependencies {
    testImplementation("junit:junit:4.13.2")
    implementation("androidx.webkit:webkit:1.13.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity:1.9.3")
    implementation("com.google.android.material:material:1.13.0")
}

import java.util.Properties

plugins {
    id("com.android.application")
}

val repoRoot: File = rootProject.projectDir.resolve("../..").canonicalFile
val rustJniLibs: File = layout.buildDirectory.dir("rustJniLibs").get().asFile
val abis: List<String> = (findProperty("relais.abis") as String? ?: "arm64-v8a,x86_64")
    .split(",").map { it.trim() }.filter { it.isNotEmpty() }
val rustUi: Boolean = (findProperty("relais.rustUi") as String? ?: "true").toBoolean()
val skipRust: Boolean = (findProperty("relais.skipRust") as String? ?: "false").toBoolean()
val relaisVersionName: String = findProperty("relais.versionName") as String? ?: "0.3.0"
val relaisVersionCode: Int = (findProperty("relais.versionCode") as String? ?: "1").toInt()

fun sdkDirectory(): String {
    System.getenv("ANDROID_HOME")?.let { return it }
    System.getenv("ANDROID_SDK_ROOT")?.let { return it }
    val local = rootProject.file("local.properties")
    if (local.exists()) {
        val props = Properties().apply { local.inputStream().use { load(it) } }
        props.getProperty("sdk.dir")?.let { return it }
    }
    error("SDK Android introuvable : définissez ANDROID_HOME ou sdk.dir dans local.properties")
}

android {
    namespace = "dev.relais.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.relais.android"
        minSdk = 28
        targetSdk = 36
        versionCode = relaisVersionCode
        versionName = relaisVersionName
        ndk { abiFilters += abis }
    }

    signingConfigs {
        // Signature de release fournie par la CI (secrets) ; sinon clé de debug.
        val keystore = System.getenv("RELAIS_KEYSTORE_FILE")
        // Secrets saisis sous Windows : fin de ligne éventuelle retirée.
        fun secret(name: String): String? = System.getenv(name)?.trimEnd('\r', '\n')?.takeIf { it.isNotEmpty() }
        if (keystore != null) {
            create("release") {
                storeFile = file(keystore)
                storePassword = secret("RELAIS_KEYSTORE_PASSWORD")
                keyAlias = secret("RELAIS_KEY_ALIAS")
                // Fichier PKCS12 (format de keytool) : un seul mot de passe pour le fichier et la clé.
                keyPassword = secret("RELAIS_KEY_PASSWORD") ?: secret("RELAIS_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets {
        getByName("main") {
            jniLibs.directories.add(rustJniLibs.path)
        }
    }

    lint {
        abortOnError = true
        // Application distribuée hors Play Store : l'exemption d'optimisation de la batterie
        // est indispensable à une connexion permanente.
        disable += listOf("BatteryLife", "ChromeOsAbiSupport")
    }

    packaging {
        jniLibs { useLegacyPackaging = true }
    }
}

// Compile la bibliothèque Rust (cœur + pont JNI + interface Slint) avec cargo-ndk.
val buildRust = tasks.register<Exec>("buildRust") {
    description = "Compile librelais_android.so pour ${abis.joinToString()}"
    enabled = !skipRust
    workingDir = repoRoot
    val sdk = sdkDirectory()
    val ndkDir = File(sdk, "ndk").listFiles()?.filter { it.isDirectory }?.maxByOrNull { it.name }
    // android.jar utilisé par le backend Android de Slint pour compiler son assistant Java.
    val androidJar = File(sdk, "platforms/android-36/android.jar").takeIf { it.exists() }
        ?: File(sdk, "platforms").listFiles()
            ?.map { File(it, "android.jar") }
            ?.filter { it.exists() }
            ?.maxByOrNull { it.parentFile.name }
    environment("ANDROID_HOME", sdk)
    environment("ANDROID_SDK_ROOT", sdk)
    ndkDir?.let { environment("ANDROID_NDK_HOME", it.path) }
    androidJar?.let { environment("ANDROID_JAR", it.path) }
    environment("RELAIS_VERSION", relaisVersionName)
    val args = mutableListOf("cargo", "ndk")
    abis.forEach { args += listOf("-t", it) }
    args += listOf("--platform", "28", "-o", rustJniLibs.path, "build", "--release", "-p", "relais-android")
    if (!rustUi) args += "--no-default-features"
    commandLine(args)
    inputs.dir(repoRoot.resolve("crates"))
    inputs.dir(repoRoot.resolve("apps/android/rust/src"))
    inputs.property("abis", abis)
    inputs.property("rustUi", rustUi)
    outputs.dir(rustJniLibs)
}

tasks.named("preBuild") { dependsOn(buildRust) }

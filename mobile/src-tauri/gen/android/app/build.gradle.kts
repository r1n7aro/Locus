import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// Release signing comes from the environment (scripts/prepare-remote-app.mjs);
// the keystore never lives in the repository. Without it, release builds stay
// unsigned and cannot be installed.
val releaseKeystore: String? = System.getenv("LOCUS_REMOTE_KEYSTORE")?.takeIf { it.isNotBlank() }

android {
    compileSdk = 36
    namespace = "com.locus.remote"
    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = file(releaseKeystore)
                storePassword = System.getenv("LOCUS_REMOTE_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("LOCUS_REMOTE_KEY_ALIAS")
                keyPassword = System.getenv("LOCUS_REMOTE_KEY_PASSWORD")
                    ?: System.getenv("LOCUS_REMOTE_KEYSTORE_PASSWORD")
            }
        }
    }
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.locus.remote"
        // The standalone package can coexist with the desktop-served version.
        if (file("../../../../dist/remote/mobile.html").isFile) {
            applicationIdSuffix = ".standalone"
            manifestPlaceholders["appLabel"] = "Locus Remote Plus"
            manifestPlaceholders["launcherLabel"] = "Locus Remote Plus"
        } else {
            manifestPlaceholders["appLabel"] = "@string/app_name"
            manifestPlaceholders["launcherLabel"] = "@string/main_activity_title"
        }
        minSdk = 24
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            if (releaseKeystore != null) {
                signingConfig = signingConfigs.getByName("release")
            }
            isMinifyEnabled = true
            proguardFiles(
                *fileTree(".") { include("**/*.pro") }
                    .plus(getDefaultProguardFile("proguard-android-optimize.txt"))
                    .toList().toTypedArray()
            )
        }
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
    buildFeatures {
        buildConfig = true
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = "tauri.build.gradle.kts")

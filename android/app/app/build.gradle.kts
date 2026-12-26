plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.soundbridge.relay"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.soundbridge.relay"
        minSdk = 29 // Android 10 (Realme 5i) — enables WIFI_MODE_FULL_LOW_LATENCY & stable AAudio
        targetSdk = 35
        versionCode = 1
        versionName = "1.0.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            // Sign release with debug keystore by default for personal sideloading convenience;
            // replace with a dedicated release keystore for Play Store distribution.
            signingConfig = signingConfigs.getByName("debug")
        }
        debug {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    // Ultra-lean dependencies only (no Jetpack Compose / Material3 / MLKit bloat -> tiny APK & <25MB RAM)
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.appcompat:appcompat:1.7.0")
}

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.p5manager.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.p5manager.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        // The native Remote Play client is built for 64-bit phones only;
        // every console-era device is one.
        ndk { abiFilters += listOf("arm64-v8a") }
        externalNativeBuild {
            cmake {
                // chiaki builds OpenSSL, json-c and miniupnpc for the phone
                // itself; see rpnative/CMakeLists.txt for the Android branch.
                arguments += listOf("-DANDROID_STL=c++_shared")
                targets += "p5rp"
            }
        }
    }

    // The repository's own key, handed in by CI through the environment.
    // Without it the release APK carries the debug signature: enough to
    // install by hand, not enough to update a differently signed copy.
    val storeFile = System.getenv("P5M_STORE_FILE")
    signingConfigs {
        if (!storeFile.isNullOrBlank()) {
            create("release") {
                this.storeFile = file(storeFile)
                storePassword = System.getenv("P5M_STORE_PASSWORD")
                keyAlias = System.getenv("P5M_KEY_ALIAS")
                keyPassword = System.getenv("P5M_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    externalNativeBuild {
        cmake {
            path = file("../../rpnative/CMakeLists.txt")
            version = "3.22.1"
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { viewBinding = true }
    packaging { resources.excludes += "/META-INF/{AL2.0,LGPL2.1}" }
}

// The core itself: the project's Rust crates, cross-compiled for the phone.
// The same code is the server in Docker and the desktop app's engine, so the
// phone runs no second implementation of anything.
val coreLib = tasks.register<Exec>("buildCore") {
    val ndk = "${System.getenv("ANDROID_NDK_HOME") ?: "${android.sdkDirectory}/ndk/27.2.12479018"}/toolchains/llvm/prebuilt/linux-x86_64"
    workingDir = file("../../core")
    environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", "$ndk/bin/aarch64-linux-android26-clang")
    environment("CC_aarch64_linux_android", "$ndk/bin/aarch64-linux-android26-clang")
    environment("AR_aarch64_linux_android", "$ndk/bin/llvm-ar")
    commandLine("cargo", "build", "--release", "-p", "p5-mobile", "--target", "aarch64-linux-android")
}

val coreJniLibs = tasks.register<Copy>("copyCore") {
    dependsOn(coreLib)
    from("../../core/target/aarch64-linux-android/release/libp5_mobile.so")
    into(layout.buildDirectory.dir("generated/coreJniLibs/arm64-v8a"))
}

// The web UI the app serves is the project's own frontend build, which vite
// writes to frontend/dist. Gradle copies it into the APK's assets, so the phone
// shows the same P5 Manager as the browser instead of a second design. Run
// `npm run build` in frontend/ first (CI does).
val webUi = tasks.register<Copy>("copyWebUi") {
    val dist = file("../../frontend/dist")
    onlyIf {
        if (!dist.exists()) logger.warn("frontend/dist is missing - the APK will have no web UI. Run: cd frontend && npm run build")
        dist.exists()
    }
    from(dist) { into("web") }
    into(layout.buildDirectory.dir("generated/webAssets"))
}

android.sourceSets["main"].assets.srcDir(layout.buildDirectory.dir("generated/webAssets"))
android.sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("generated/coreJniLibs"))
// The merges are what package assets and native libraries, so those are what
// have to wait for the copies.
tasks.matching { it.name == "preBuild" || (it.name.startsWith("merge") && it.name.endsWith("Assets")) }
    .configureEach { dependsOn(webUi) }
tasks.matching { it.name == "preBuild" || (it.name.startsWith("merge") && it.name.endsWith("JniLibFolders")) }
    .configureEach { dependsOn(coreJniLibs) }

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.constraintlayout:constraintlayout:2.2.0")
    // QR scanning for the server address the web UI shows.
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    testImplementation("junit:junit:4.13.2")
    // android.jar's org.json is a stub in unit tests; the real one, only there.
    testImplementation("org.json:json:20231013")
}

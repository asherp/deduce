plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("io.github.takahirom.roborazzi")
}

android {
    namespace = "app.deduce.wallet"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.deduce.wallet"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        // Pixel 10 is arm64; x86_64 is for the emulator.
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }

    // CI sets DEDUCE_KEYSTORE (+ password, alias, key password env vars) from
    // repo secrets so every release build has the same signature and updates
    // in place. Without it, release builds use the debug key.
    val releaseKeystore = System.getenv("DEDUCE_KEYSTORE")?.let { file(it) }?.takeIf { it.exists() }
    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = releaseKeystore
                storePassword = System.getenv("DEDUCE_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("DEDUCE_KEY_ALIAS")
                keyPassword = System.getenv("DEDUCE_KEY_PASSWORD")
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
    buildFeatures { compose = true }
    // Screenshot tests render the real screens on the JVM (Robolectric +
    // Roborazzi): `./gradlew recordRoborazziDebug`, PNGs land in
    // app/build/outputs/roborazzi/.
    testOptions { unitTests { isIncludeAndroidResources = true } }

    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("rust/jniLibs"))
    sourceSets["main"].java.srcDir(layout.buildDirectory.dir("rust/kotlin"))
}

kotlin {
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

// Build the Rust core (crates/deduce-ffi) for Android and generate its
// Kotlin bindings. Needs cargo, cargo-ndk, protoc and the NDK; see README.
val rustProfile = (findProperty("rustProfile") as String?) ?: "release"
val buildRust by tasks.registering(Exec::class) {
    val repo = rootProject.projectDir.parentFile
    workingDir = repo
    commandLine("bash", "scripts/build-android-rust.sh", rustProfile, layout.buildDirectory.dir("rust").get().asFile.absolutePath)
    inputs.dir(repo.resolve("crates"))
    inputs.file(repo.resolve("Cargo.lock"))
    inputs.file(repo.resolve("scripts/build-android-rust.sh"))
    outputs.dir(layout.buildDirectory.dir("rust"))
}
tasks.named("preBuild") { dependsOn(buildRust) }

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2025.10.01")
    implementation(composeBom)
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.activity:activity-compose:1.11.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.4")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.4")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    // UniFFI's Kotlin bindings call the Rust library through JNA.
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    debugImplementation("androidx.compose.ui:ui-tooling")
    debugImplementation("androidx.compose.ui:ui-test-manifest")

    testImplementation(composeBom)
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.robolectric:robolectric:4.18.1")
    testImplementation("androidx.compose.ui:ui-test-junit4")
    testImplementation("io.github.takahirom.roborazzi:roborazzi:1.82.0")
    testImplementation("io.github.takahirom.roborazzi:roborazzi-compose:1.82.0")
    testImplementation("io.github.takahirom.roborazzi:roborazzi-junit-rule:1.82.0")
}

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "gh.makargravanov"
    compileSdk = 36

    defaultConfig {
        applicationId = "gh.makargravanov"
        minSdk = 34
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.getByName("debug")
            isDebuggable = false
        }
    }

    lint {
        checkReleaseBuilds = false
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDir(layout.buildDirectory.dir("rustJniLibs"))
        }
    }
}

kotlin {
    jvmToolchain(21)
}

val cargoBuildAndroid by tasks.registering(Exec::class) {
    workingDir = rootProject.projectDir.parentFile
    commandLine(
        "cargo",
        "build",
        "-p",
        "jetmic-android-native",
        "--target",
        "aarch64-linux-android",
        "--release",
    )
}

val syncRustJniLibs by tasks.registering(Copy::class) {
    dependsOn(cargoBuildAndroid)
    from(rootProject.projectDir.parentFile.resolve("target/aarch64-linux-android/release/libjetmic_android_native.so"))
    into(layout.buildDirectory.dir("rustJniLibs/arm64-v8a"))
}

tasks.named("preBuild") {
    dependsOn(syncRustJniLibs)
}

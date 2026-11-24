plugins { id("com.android.application") }
android {
    namespace = "com.rvah.tor"
    compileSdk = 37
    defaultConfig {
        applicationId = "com.rvah.tor"
        minSdk = 30
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a") }
    }
    buildFeatures { buildConfig = true }
    sourceSets["main"].kotlin.directories.add("src/main/generated")
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    testOptions { unitTests.isReturnDefaultValues = true }
}
kotlin { compilerOptions.jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
dependencies {
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    debugImplementation("androidx.media3:media3-exoplayer:1.11.1")
    implementation("androidx.annotation:annotation:1.9.1")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
}

val verifyNativeArtifacts by tasks.registering {
    doLast {
        for (abi in listOf("armeabi-v7a", "arm64-v8a")) {
            check(file("src/main/jniLibs/$abi/librvah_tor_ffi.so").isFile) {
                "Missing $abi native companion; run ../build-rust.sh first"
            }
        }
    }
}
tasks.named("preBuild") { dependsOn(verifyNativeArtifacts) }

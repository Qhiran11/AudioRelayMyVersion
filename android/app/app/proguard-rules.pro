# Keep JNI bridge methods called from Rust native library
-keep class com.soundbridge.relay.NativeEngine {
    native <methods>;
}
-keepclassmembers class com.soundbridge.relay.NativeEngine {
    *;
}

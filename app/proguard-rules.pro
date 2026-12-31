# PT bug finder — Surgical R8 rules for AGP 9.5+ full mode.
# NOTE: AGP 9.1+ enables R8 class repackaging to the unnamed default package by default.
# Do NOT add `-dontrepackage` globally or broad package wildcards (`com.perfetto.ptbugfinder.**`).
# Only JNI bridge classes and native-invoked callback interfaces are pinned to their exact
# package, class name, and member descriptors so all other app code stays fully optimized.

# Preserve Rust JNI bridge exact FQCN (prevents repackaging/obfuscation) and native signatures.
-keep class com.perfetto.ptbugfinder.nativebridge.NativeRustBridge {
    native <methods>;
    public static native void nativeOnTrimMemory(int);
    public static native java.lang.String nativeGenerateCopyPayload(long, java.lang.String);
    public static native java.lang.String nativeExportToFd(long, java.lang.String, int);
    public static native java.lang.String nativeExportToPath(long, java.lang.String, java.lang.String);
}
-keepclassmembers,includedescriptorclasses class com.perfetto.ptbugfinder.nativebridge.NativeRustBridge {
    native <methods>;
    public static native void nativeOnTrimMemory(int);
    public static native java.lang.String nativeGenerateCopyPayload(long, java.lang.String);
    public static native java.lang.String nativeExportToFd(long, java.lang.String, int);
    public static native java.lang.String nativeExportToPath(long, java.lang.String, java.lang.String);
}

# Preserve C++20 Vulkan renderer JNI bridge exact FQCN and native signatures.
-keep class com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge {
    native <methods>;
    public final native void nativeSetViewMode(int);
    public final native void nativeSetRenderPaused(boolean);
}
-keepclassmembers,includedescriptorclasses class com.perfetto.ptbugfinder.nativebridge.NativeRendererBridge {
    native <methods>;
    public final native void nativeSetViewMode(int);
    public final native void nativeSetRenderPaused(boolean);
}

# Preserve native-invoked AI SSE streaming callback interface exact FQCN and method descriptors.
-keep interface com.perfetto.ptbugfinder.nativebridge.AiStreamCallback {
    public abstract void onChunk(java.lang.String);
    public abstract void onComplete(java.lang.String);
    public abstract void onError(java.lang.String, java.lang.String);
}
-keepclassmembers,includedescriptorclasses interface com.perfetto.ptbugfinder.nativebridge.AiStreamCallback {
    public abstract void onChunk(java.lang.String);
    public abstract void onComplete(java.lang.String);
    public abstract void onError(java.lang.String, java.lang.String);
}

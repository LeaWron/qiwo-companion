package org.fcitx.fcitx5.android.qiwo.assistant;
import java.nio.file.*;
import java.nio.charset.StandardCharsets;
public final class SharedCore {
    private static native String callNative(String command, String payload);
    public static void main(String[] args) throws Exception {
        System.load(Paths.get(args[0]).toAbsolutePath().toString());
        Path parent=Files.createTempDirectory("qiwo-jni-");
        Path root=Files.createDirectory(parent.resolve("手机😀"));
        Path state=Files.createDirectory(root.resolve(".qiwo-sync"));
        Path result=state.resolve("file-sync-result.json");
        Files.write(result, ("{\"id\":\""+"a".repeat(64)+"\",\"outcome\":\"succeeded\"}").getBytes(StandardCharsets.UTF_8));
        String payload="{\"request\":{\"frontend\":\"qiwo-android\",\"rimeUserDir\":\""+root.toString().replace("\\","\\\\")+
            "\",\"remoteUrl\":null,\"username\":null,\"password\":null,\"deviceId\":\"android-phone\",\"mode\":\"sync\",\"dryRun\":false}}";
        String response=callNative("sync_pending_state",payload);
        if(!response.contains("\"ok\":true") || !response.contains("succeeded")) throw new AssertionError(response);
        response=callNative("unknown",payload);
        if(!response.contains("\"ok\":false") || !response.contains("未知")) throw new AssertionError(response);
        Files.delete(result);Files.delete(state);Files.delete(root);Files.delete(parent);
        System.out.println("PASS: actual JVM JNI ABI, Unicode directory, shared pending receipts and structured errors");
    }
}

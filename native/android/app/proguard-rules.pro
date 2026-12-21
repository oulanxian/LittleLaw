# JNI 入口按类名+方法名解析,混淆后找不到符号,必须保留。
-keep class dev.littlelaw.android.core.LlCore { native <methods>; }
-keep class dev.littlelaw.android.core.LlCore$* { *; }
# llwebrtc JNI 回调按名解析(onNativeEvent/onNativeMedia)。
-keep class dev.littlelaw.android.webrtc.LlRtcPeer { native <methods>; }
-keep class dev.littlelaw.android.webrtc.LlRtcPeer$* { *; }
-keepclassmembers class dev.littlelaw.android.webrtc.LlRtcPeer {
    void onNativeEvent(java.lang.String);
    void onNativeMedia(int, int, byte[], int, int);
}

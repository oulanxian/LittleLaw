# JNI 入口按类名+方法名解析,混淆后找不到符号,必须保留。
-keep class dev.littlelaw.android.core.LlCore { native <methods>; }
-keep class dev.littlelaw.android.core.LlCore$* { *; }

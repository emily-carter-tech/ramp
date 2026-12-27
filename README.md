# RAMP — Rust Android Media Player

一个用 Rust 写播放内核的 Android 媒体播放器。Rust 通过 JNI 暴露 libmpv 的能力，
Kotlin 负责界面和生命周期。

## 架构

```
┌──────────────────────────────────────────┐
│  Kotlin (app/)                           │
│  MainActivity ──► MpvPlayer ──► MpvJni   │
└──────────────────────┬───────────────────┘
                       │ JNI
┌──────────────────────▼───────────────────┐
│  Rust (jni-bridge/)  libramp_jni.so      │
│  静态 Engine 槽 + 事件转发              │
└──────────────────────┬───────────────────┘
                       │
┌──────────────────────▼───────────────────┐
│  Rust (core/)        ramp-core           │
│  Engine: 线程安全 libmpv 封装            │
│  property / track / events               │
└──────────────────────┬───────────────────┘
                       │ FFI
┌──────────────────────▼───────────────────┐
│  libmpv.so + ffmpeg (arm64-v8a)          │
│  解码: mediacodec 硬解 · 输出: opensles  │
└──────────────────────────────────────────┘
```

- **core/** — `ramp-core`，对 libmpv client API 的安全封装：`Engine`（Arc 共享句柄 + Mutex 串行化）、
  `PropertyMap` 快照、`Track` 解析、事件通道。
- **jni-bridge/** — `ramp-jni`，编译成 `libramp_jni.so`。全局引擎槽 + 事件接收器，所有 JNI 入口
  异常安全（错误转 Java 异常，不 panic 穿越 FFI）。`JNI_OnLoad` 里调用
  `av_jni_set_java_vm`，`nativeSetAppContext` 调用 `av_jni_set_android_app_ctx`
  （两者都在 `libavcodec.so` 中导出，见下文）。
- **app/** — Android 应用。`MpvJni` 声明 native 方法，`MpvPlayer` 用单线程 executor 串行化所有
  native 调用并驱动 200ms 轮询，`MainActivity` 处理 SAF 选片、Surface 回调和控制条。

## 构建

依赖：Rust（含 `aarch64-linux-android` target）、cargo-ndk、Android SDK（platform 34、build-tools 34）、
Android NDK r26+、JDK 17+。

```bash
# 一键：拉 libmpv → 交叉编译 Rust → Gradle 打包
./scripts/build-apk.sh
```

分步：

```bash
./scripts/fetch-mpv.sh      # 从 mpv-android release APK 解出 libmpv + ffmpeg
./scripts/build-native.sh   # cargo-ndk 编译 libramp_jni.so 到 jniLibs
./gradlew assembleDebug     # 打 debug APK
```

产物在 `app/build/outputs/apk/debug/`。

### GitHub Actions

仓库自带 `.github/workflows/build-apk.yml`：向 `main` 分支 push 或在 Actions 页面手动
`workflow_dispatch` 即可在 `ubuntu-24.04` 上自动完成
`fetch-mpv.sh → build-native.sh → keytool 生成 debug.keystore → gradlew assembleDebug`，
并通过 `actions/upload-artifact@v4` 上传 `app/build/outputs/apk/debug/*.apk`
（artifact 名 `ramp-debug-apk-arm64`）。

## 功能

- 本地视频/音频播放（SAF 选片 / 外部应用 ACTION_VIEW 分享，`content://` 转 `fd://` 交给 mpv）
- mediacodec 硬件解码（`vo=mediacodec_embed` + 运行时 `hwdec=mediacodec`）
- 播放/暂停、±10s、进度条拖动、音量、倍速
- 事件回调：文件加载完成、播放结束、空闲

## 说明

- 当前只打包 `arm64-v8a`。要加 ABI，在 `scripts/fetch-mpv.sh` 里换对应 APK，并给 `cargo ndk`
  加目标。
- libmpv 采用 LGPL 构建时可直接随 APK 分发；GPL 构建需遵守 GPLv2+。发布前确认
  `libmpv.so` 的许可版本。
- 渲染走 `vo=mediacodec_embed`：启动时 `vo=null` 先 init（无 surface 时 mediacodec vo 无法 preinit），
  Surface 就绪后 `nativeAttachSurface` 把 Surface 全局引用（jobject 地址）经 `wid` 交给 mpv，
  再运行时切 `vo=mediacodec_embed` 并打开 `hwdec=mediacodec`——
  与 mpv-android 官方 app 的时序一致。
  mpv 用 `av_jni_get_java_vm()` 拿到 `JNIEnv` 后才会调用 `ANativeWindow_fromSurface()`，
  所以 `libramp_jni.so` 的 `JNI_OnLoad` 必须先调用 `av_jni_set_java_vm`（此前缺失，导致视频输出
  初始化失败/崩溃）；同时 `libmpv.so` 本身也引用了 `av_jni_get_java_vm`。
- `content://` 优先用 `ContentResolver.openFileDescriptor()` 拿 fd 转 `fd://<fd>`
  （`ParcelFileDescriptor` 保存在 Activity 字段里直到下次打开/销毁才关闭，否则 mpv 读到一半
  fd 就被回收）；拿不到 fd 时退回直接传 `content://` URI，走 FFmpeg 的 `android_content`
  协议（需要上面注册的 JavaVM + application context）。
- 未经真机验证：机器无 KVM 跑不了模拟器。装到 arm64 真机测试；闪退时抓
  `adb logcat -d | grep -E "ramp|mpv|RAMP-DIAG"` 发给我。

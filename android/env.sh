export V=$HOME/.cache/vdroid
export ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$HOME/.cache/zzz-android/android-ndk-r30}
export TOOL=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
export PATH=$TOOL:$PATH
export CC_aarch64_linux_android=$TOOL/aarch64-linux-android29-clang
export CXX_aarch64_linux_android=$CC_aarch64_linux_android++
export AR_aarch64_linux_android=$TOOL/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CC_aarch64_linux_android
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="--sysroot=$V/sys -C link-arg=-Wl,-z,max-page-size=16384"
export CARGO_TARGET_DIR=$V/target
export CARGO_PROFILE_DEV_DEBUG=0
export RUSTC=$V/sys/bin/rustc
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--target=aarch64-linux-android29 --sysroot=$TOOL/../sysroot"

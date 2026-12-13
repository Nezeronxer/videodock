#!/bin/bash
set -eu
source android/env.sh
cd "$V/ffmpeg-7.1.2"
./configure --arch=aarch64 --target-os=android --enable-cross-compile --cc="$CC_aarch64_linux_android" --cxx="$CXX_aarch64_linux_android" --ar=llvm-ar --nm=llvm-nm --ranlib=llvm-ranlib --strip=llvm-strip --extra-ldflags="-pie -Wl,-z,max-page-size=16384" --disable-autodetect --enable-libmp3lame --extra-cflags="-I$V/lame/include" --extra-ldflags="-L$V/lame/lib" --disable-network --disable-doc --disable-debug --disable-ffplay --disable-avdevice --disable-encoders --enable-encoder=rawvideo,libmp3lame,aac,flac,pcm_s16le,pcm_s24le,pcm_s32le,alac,movtext,subrip,webvtt --disable-decoders --enable-decoder=h264,hevc,vp9,av1,vp8,aac,opus,vorbis,mp3,flac,webvtt,subrip,ass,pcm_s16le --disable-filters --enable-filter=aresample,aformat,anull,null,format,scale,trim,atrim,volume,transpose,hflip,vflip
make -j6

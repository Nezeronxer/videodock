#!/bin/bash
set -eu
source android/env.sh
cd "$V"
echo 'ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e  lame.tar.gz' | sha256sum -c -
tar xzf lame.tar.gz
cd lame-3.100
CC="$CC_aarch64_linux_android" AR=llvm-ar RANLIB=llvm-ranlib CFLAGS="-fPIC -O2" ./configure --host=aarch64-linux-android --prefix="$V/lame" --disable-frontend --disable-shared --disable-decoder
make -j5 install

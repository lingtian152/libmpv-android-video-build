# --------------------------------------------------

if [ ! -f "deps" ]; then
  sudo rm -r deps
fi
if [ ! -f "prefix" ]; then
  sudo rm -r prefix
fi

./download.sh || exit 1
./patch.sh || exit 1

# --------------------------------------------------

if [ ! -f "scripts/ffmpeg" ]; then
  rm scripts/ffmpeg.sh
fi
cp flavors/default.sh scripts/ffmpeg.sh

# --------------------------------------------------

./build.sh || exit 1

# --------------------------------------------------

cd deps/media_kit/media_kit_native_event_loop || exit 1

flutter create --org com.alexmercerind --template plugin_ffi --platforms=android .

if ! grep -q android "pubspec.yaml"; then
  printf "      android:\n        ffiPlugin: true\n" >> pubspec.yaml
fi

flutter pub get

cp -a ../../mpv/include/mpv/. src/include/

cd example || exit 1

flutter clean
flutter build apk --release

unzip -q -o build/app/outputs/apk/release/app-release.apk -d build/app/outputs/apk/release

cd build/app/outputs/apk/release/ || exit 1

# --------------------------------------------------

rm -r lib/*/libapp.so
rm -r lib/*/libflutter.so

# archs=("arm64-v8a" "armeabi-v7a" "x86" "x86_64")
# pairs=("aarch64-linux-android" "arm-linux-androideabi" "i686-linux-android" "x86_64-linux-android")

# for i in "${!archs[@]}"; do
#     arch=${archs[$i]}
#     pair=${pairs[$i]}
#     cp ../../../../../../../../../prefix/${arch}/lib/{libsrt.so,libmbedcrypto.so,libmbedtls.so,libmbedx509.so} lib/${arch}
#     cp ../../../../../../../../../sdk/android-sdk-linux/ndk/25.2.9519653/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/${pair}/libc++_shared.so lib/${arch}
# done

# Flutter's Android APK currently packages arm64-v8a, armeabi-v7a and
# x86_64. Only create archives for ABIs actually present in the APK; an
# absent ABI (notably legacy x86) must not emit an empty JAR or fail the build.
for abi in arm64-v8a armeabi-v7a x86 x86_64; do
  if [ -d "lib/${abi}" ] && find "lib/${abi}" -maxdepth 1 -type f -name 'libmpv.so' -print -quit | grep -q .; then
    zip -q -r "default-${abi}.jar" "lib/${abi}"
  else
    echo "Skipping ${abi}: no libmpv.so packaged in APK"
  fi
done

mkdir -p ../../../../../../../../../../output

cp *.jar ../../../../../../../../../../output

md5sum *.jar

cd ../../../../../../../../..

# --------------------------------------------------

# zip -q -r debug-symbols-default.zip prefix/*/lib

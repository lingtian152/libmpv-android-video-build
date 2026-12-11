#!/bin/bash -e

. ../../include/depinfo.sh
. ../../include/path.sh

build=_build$ndk_suffix

if [ "$1" == "build" ]; then
	true
elif [ "$1" == "clean" ]; then
	rm -rf $build
	exit 0
else
	exit 255
fi

# Build the Rust PCM DSP as an Android-target static library and link it into libmpv.
rust_dir="$DIR/rust/audio_dsp"
if [ -z "${rust_target:-}" ]; then
    echo "Rust target triple was not configured for this Android ABI" >&2
    exit 1
fi
target_key=${rust_target^^}
target_key=${target_key//-/_}
cargo_linker_var="CARGO_TARGET_${target_key}_LINKER"
export "$cargo_linker_var=$CC"
CARGO_TARGET_DIR="$rust_dir/target" cargo build \
    --manifest-path "$rust_dir/Cargo.toml" \
    --target "$rust_target" --release
export LDFLAGS="$LDFLAGS -L$rust_dir/target/$rust_target/release -lpiliplus_audio_dsp -ldl -lm"

unset CC CXX # meson wants these unset

meson setup $build --cross-file "$prefix_dir"/crossfile.txt \
	--strip \
	--prefer-static \
	--default-library shared \
	-Dgpl=false \
	-Dlibmpv=true \
	-Dbuild-date=false \
 	-Dlua=disabled \
 	-Dcplayer=false \
	-Diconv=disabled \
	-Dvulkan=disabled \
 	-Dmanpage-build=disabled

ninja -C $build -j$cores
DESTDIR="$prefix_dir" ninja -C $build install

# Fail the ABI build if the Rust C ABI was discarded or not linked into libmpv.
for symbol in pili_audio_dsp_create pili_audio_dsp_set_gains pili_audio_dsp_process pili_audio_dsp_destroy; do
    llvm-nm -D "$prefix_dir/lib/libmpv.so" | grep -q "$symbol" || {
        echo "Missing Rust DSP symbol in libmpv.so: $symbol" >&2
        exit 1
    }
done

ln -sf "$prefix_dir"/lib/libmpv.so "$native_dir"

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
rust_archive="$rust_dir/target/$rust_target/release/libpiliplus_audio_dsp.a"
if [ ! -f "$rust_archive" ]; then
    echo "Rust PCM DSP archive was not produced: $rust_archive" >&2
    exit 1
fi
export LDFLAGS="$LDFLAGS -L$(dirname "$rust_archive") -lpiliplus_audio_dsp -ldl -lm"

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

# Verify the Rust C ABI was linked into the unstripped libmpv build. Checking
# the regular symbol table also works when the final shared object hides local
# implementation symbols from its dynamic symbol table.
mpv_library=$(find "$build" -type f -name 'libmpv.so*' -print -quit)
if [ -z "$mpv_library" ]; then
    echo "Could not locate the built libmpv shared library" >&2
    exit 1
fi
for symbol in pili_audio_dsp_create pili_audio_dsp_set_gains pili_audio_dsp_process pili_audio_dsp_destroy; do
    llvm-nm --defined-only "$mpv_library" | grep -q "$symbol" || {
        echo "Missing Rust DSP symbol in libmpv.so: $symbol" >&2
        exit 1
    }
done

ln -sf "$prefix_dir"/lib/libmpv.so "$native_dir"

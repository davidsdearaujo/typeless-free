#!/usr/bin/env bash
# Builds the Windows .exe files on macOS, without Windows or Docker.
# Needs: rustup, cmake, git, python3 and the Xcode command line tools.
# Everything else is fetched into target/win-toolchain.
#
#   scripts/cross-windows.sh            build everything into dist/windows
#   scripts/cross-windows.sh engines    build only the inference workers
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
tc=$root/target/win-toolchain
triple=x86_64-pc-windows-gnullvm
llvm=20261215
vulkan=vulkan-sdk-1.4.370.0
shaderc=v2026.5
mkdir -p "$tc"

if [[ ! -d $tc/llvm ]]; then
  curl -fL "https://github.com/mstorsjo/llvm-mingw/releases/download/$llvm/llvm-mingw-$llvm-ucrt-macos-universal.tar.xz" -o "$tc/llvm.tar.xz"
  mkdir "$tc/llvm.tmp" && tar xf "$tc/llvm.tar.xz" -C "$tc/llvm.tmp" --strip-components 1
  # Without the import libraries the linker has to use the static C++ runtime.
  rm "$tc"/llvm.tmp/*-w64-mingw32/lib/lib{c++,unwind}.dll.a
  mv "$tc/llvm.tmp" "$tc/llvm" && rm "$tc/llvm.tar.xz"
fi

# A Vulkan SDK in miniature: headers, the shader compiler, and an import
# library for vulkan-1.dll (which ships with every GPU driver).
sdk=$tc/vulkan
if [[ ! -x $sdk/bin/glslc ]]; then
  rm -rf "$tc/src" && mkdir -p "$tc/src" "$sdk/bin" "$sdk/lib"
  for repo in Vulkan-Headers SPIRV-Headers; do
    git -c advice.detachedHead=false clone -q --depth 1 -b $vulkan "https://github.com/KhronosGroup/$repo" "$tc/src/$repo"
    cmake -S "$tc/src/$repo" -B "$tc/src/$repo/build" -DCMAKE_INSTALL_PREFIX="$sdk" -DSPIRV_HEADERS_ENABLE_TESTS=OFF >/dev/null
    cmake --install "$tc/src/$repo/build" >/dev/null
  done
  { echo 'LIBRARY vulkan-1.dll'; echo EXPORTS
    grep -ohE 'VKAPI_CALL vk[A-Za-z0-9]+' "$sdk"/include/vulkan/vulkan_{core,win32}.h | awk '{print $2}' | sort -u
  } > "$sdk/vulkan-1.def"
  "$tc/llvm/bin/llvm-dlltool" -m i386:x86-64 -d "$sdk/vulkan-1.def" -l "$sdk/lib/libvulkan-1.a"
  git -c advice.detachedHead=false clone -q --depth 1 -b $shaderc https://github.com/google/shaderc "$tc/src/shaderc"
  (cd "$tc/src/shaderc" && ./utils/git-sync-deps >/dev/null)
  cmake -S "$tc/src/shaderc" -B "$tc/src/shaderc/build" -DCMAKE_BUILD_TYPE=Release \
    -DSHADERC_SKIP_TESTS=ON -DSHADERC_SKIP_EXAMPLES=ON -DSHADERC_SKIP_COPYRIGHT_CHECK=ON >/dev/null
  cmake --build "$tc/src/shaderc/build" --target glslc_exe -j "$(sysctl -n hw.ncpu)" >/dev/null
  cp "$tc/src/shaderc/build/glslc/glslc" "$sdk/bin/glslc"
  rm -rf "$tc/src"
fi

rustup target add $triple >/dev/null 2>&1
export PATH=$tc/llvm/bin:$sdk/bin:$PATH
export VULKAN_SDK=$sdk Vulkan_ROOT=$sdk CMAKE_PREFIX_PATH=$sdk
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang++
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
# llama.cpp's bundled HTTP library uses Windows 10 file APIs.
export CFLAGS_x86_64_pc_windows_gnullvm=-D_WIN32_WINNT=0x0A00
export CXXFLAGS_x86_64_pc_windows_gnullvm=-D_WIN32_WINNT=0x0A00
export AR_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-ar
export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnullvm="--target=x86_64-w64-mingw32 --sysroot=$tc/llvm/x86_64-w64-mingw32"

# ggml calls its MinGW archives "ggml.a" while rustc and the build scripts look
# for "libggml.a". Give every such archive its usual name after each build.
cat > "$tc/cmake" <<EOF
#!/bin/sh
"$(command -v cmake)" "\$@" || exit
[ "\$1" = --build ] || exit 0
find "\$2" "\$2/../lib" -name 'ggml*.a' 2>/dev/null | while read -r lib; do
  ln -f "\$lib" "\$(dirname "\$lib")/lib\$(basename "\$lib")"
done
EOF
chmod +x "$tc/cmake"
export CMAKE=$tc/cmake
static="-C target-feature=+crt-static -C link-args=-static -C link-args=-ladvapi32 -L native=$sdk/lib"
out=$root/target/$triple/release

# Any x86 PC since 2013 has these; without them CPU inference crawls.
export TRANSCRIBE_CMAKE_ARGS="-DGGML_NATIVE=OFF -DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON"
RUSTFLAGS="$static -C target-feature=+avx,+avx2,+fma,+f16c,+bmi2" \
  cargo build --release --target $triple -p engine-stt -p engine-llm -p vulkan-stub --features engine-stt/vulkan,engine-llm/vulkan
[[ "${1:-}" == engines ]] && exit 0

ENGINE_DIR=$out RUSTFLAGS="$static" cargo build --release --target $triple -p server -p client
mkdir -p dist/windows
cp "$out/typeless-server.exe" "$out/typeless-free.exe" dist/windows/
ls -la dist/windows

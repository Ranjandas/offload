project(
  'offload',
  'rust',
  version: '0.1.0',
  meson_version: '>= 1.0.0',
  license: 'GPL-3.0-or-later',
)

app_id = 'io.github.ranjandas.Offload'
prefix = get_option('prefix')
bindir = prefix / get_option('bindir')
datadir = prefix / get_option('datadir')

dependency('gtk4', version: '>= 4.14')
dependency('libadwaita-1', version: '>= 1.6')

cargo = find_program('cargo', required: true)
find_program('blueprint-compiler', required: true)
find_program('glib-compile-resources', required: true)

cargo_options = ['--manifest-path', meson.project_source_root() / 'Cargo.toml']
cargo_options += ['--target-dir', meson.project_build_root() / 'cargo-target']

if get_option('buildtype') == 'release'
  cargo_options += ['--release']
  rust_target = 'release'
else
  rust_target = 'debug'
endif

cargo_build = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: meson.project_name(),
  console: true,
  install: true,
  install_dir: bindir,
  command: [
    'sh', '-c',
    'set -e; ' +
    'CARGO_HOME="${CARGO_HOME:-$1}"; export CARGO_HOME; ' +
    'shift; ' +
    'OUT="$1"; BIN="$2"; shift 2; ' +
    '"$@" && install -m755 "$BIN" "$OUT"',
    '--',
    meson.project_build_root() / 'cargo-home',
    '@OUTPUT@',
    meson.project_build_root() / 'cargo-target' / rust_target / meson.project_name(),
    cargo, 'build', cargo_options,
  ],
)

subdir('data')

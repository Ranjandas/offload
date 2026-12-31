desktop_conf = configuration_data()
desktop_conf.set('app_id', app_id)

desktop_configured = configure_file(
  input: 'io.github.ranjandas.Offload.desktop.in',
  output: app_id + '.desktop',
  configuration: desktop_conf,
  install: true,
  install_dir: datadir / 'applications',
)

desktop_utils = find_program('desktop-file-validate', required: false)
if desktop_utils.found()
  test('validate-desktop', desktop_utils, args: [desktop_configured])
endif

metainfo_conf = configuration_data()
metainfo_conf.set('app_id', app_id)
metainfo_conf.set('version', meson.project_version())

metainfo_configured = configure_file(
  input: 'io.github.ranjandas.Offload.metainfo.xml.in',
  output: app_id + '.metainfo.xml',
  configuration: metainfo_conf,
  install: true,
  install_dir: datadir / 'metainfo',
)

appstreamcli = find_program('appstreamcli', required: false)
if appstreamcli.found()
  test('validate-metainfo', appstreamcli, args: ['validate', '--no-net', '--explain', metainfo_configured])
endif

install_data(
  'io.github.ranjandas.Offload.gschema.xml',
  install_dir: datadir / 'glib-2.0' / 'schemas',
)

compile_schemas = find_program('glib-compile-schemas', required: false)
if compile_schemas.found()
  test('validate-gschema', compile_schemas, args: ['--strict', '--dry-run', meson.current_source_dir()])
endif

install_data(
  'icons/hicolor/scalable/apps/io.github.ranjandas.Offload.svg',
  install_dir: datadir / 'icons' / 'hicolor' / 'scalable' / 'apps',
)

install_data(
  'icons/hicolor/symbolic/apps/io.github.ranjandas.Offload-symbolic.svg',
  install_dir: datadir / 'icons' / 'hicolor' / 'symbolic' / 'apps',
)

foreach sz : ['16', '24', '32', '48', '64', '128', '256', '512']
  install_data(
    'icons/hicolor' / (sz + 'x' + sz) / 'apps/io.github.ranjandas.Offload.png',
    install_dir: datadir / 'icons' / 'hicolor' / (sz + 'x' + sz) / 'apps',
  )
endforeach

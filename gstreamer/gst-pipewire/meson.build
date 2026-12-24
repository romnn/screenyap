# PipeWire's own GStreamer plugin, which its build can only make as a module to load at run time.
# Its sources are in src/gst, beside the SPA headers.
project('gst-pipewire', 'c', version: '1.0.3', default_options: ['c_std=gnu11'])

config = configuration_data()
config.set_quoted('PACKAGE', meson.project_name())
config.set_quoted('PACKAGE_VERSION', meson.project_version())
configure_file(output: 'config.h', configuration: config)

sources = []
foreach name : ['', 'core', 'clock', 'format', 'pool', 'sink', 'src']
  sources += 'src/gst/gstpipewire' + name + '.c'
endforeach

plugin_dir = get_option('libdir') / 'gstreamer-1.0'
gstpipewire = static_library('gstpipewire', sources,
  include_directories: include_directories('.', 'src'),
  # The one name the oldest system's libpipewire does not declare; it ignores the flag.
  c_args: '-DPW_STREAM_FLAG_ASYNC=1024',
  dependencies: [
    dependency('gstreamer-1.0'),
    dependency('gstreamer-allocators-1.0'),
    dependency('gstreamer-audio-1.0'),
    dependency('gstreamer-base-1.0'),
    dependency('gstreamer-net-1.0'),
    dependency('gstreamer-video-1.0'),
    dependency('libpipewire-0.3'),
  ],
  install: true,
  install_dir: plugin_dir)
import('pkgconfig').generate(gstpipewire, install_dir: plugin_dir / 'pkgconfig')

# GStreamer's build reads this and registers the plugin with its own.
plugins = [gstpipewire]

# Builds the static GStreamer that screenyap links on Linux, with only the plugins it uses and the
# codecs behind them, into the folder `docker build --output` names.

# The oldest system the Linux binary runs on: both GStreamer and screenyap are compiled here, since
# a program needs at least the glibc it was built with.
FROM ubuntu:22.04 AS oldest
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates pkg-config libpipewire-0.3-0 libpulse0

# What `scripts/package.sh` compiles screenyap in, with the Rust toolchain of the machine.
FROM oldest AS screenyap
RUN apt-get update && apt-get install -y --no-install-recommends clang cmake

FROM oldest AS tools
RUN apt-get update && apt-get install -y --no-install-recommends \
        bison flex git nasm ninja-build python3-venv libpipewire-0.3-dev libpulse-dev \
    && python3 -m venv /opt/meson && /opt/meson/bin/pip install meson==1.13.1
WORKDIR /src

# GStreamer 1.28.10, and PipeWire 1.0.3, since later plugins need a newer libpipewire than the oldest
# system has.
FROM tools AS fetched
ADD https://gitlab.freedesktop.org/gstreamer/gstreamer.git#fea5694389465beb0db27ded66e40c9be4e705bf gstreamer
ADD https://gitlab.freedesktop.org/pipewire/pipewire.git#6ab86209f23a841de7eac6bc0c1009aceb9ffd87 pipewire
# GStreamer names the first three by branches and tags, which can move.
RUN cd gstreamer/subprojects \
    && sed -i 's/^revision *=.*/revision = cde7209117ec2be9da087b9e5f96d48450fdecd2/' FFmpeg.wrap \
    && sed -i 's/^revision *=.*/revision = ecc833a37945073a779b42b1a9f20c4454a62fbb/' x264.wrap \
    && sed -i 's/^revision *=.*/revision = 141218e37a1da2ffa1f3f1c996092f61782f3235/' orc.wrap \
    && cd .. && /opt/meson/bin/meson subprojects download \
        FFmpeg x264 orc glib gvdb libffi pcre2 zlib

# Everything the build compiles, which a release publishes.
# From its source archive, `--build-context sources=gstreamer/sources` takes the place of this.
FROM scratch AS sources
COPY --from=fetched /src /

FROM tools AS build
COPY --from=sources / .
COPY early-audio.patch .
RUN patch -d gstreamer -p1 < early-audio.patch
COPY gst-pipewire gstreamer/subprojects/gst-pipewire
# The plugin brings the headers of SPA, PipeWire's data formats, but is compiled with the oldest
# system's headers of libpipewire: with newer ones it would read fields that library does not write.
RUN cd gstreamer/subprojects/gst-pipewire && mkdir src \
    && cp -r /src/pipewire/src/gst /src/pipewire/spa/include/spa src \
    && cat frame-times.patch lost-stream.patch ten-bit-formats.patch | patch -d src -p1

# GStreamer links to this library wherever it finds it, for Solaris, and then nothing links to
# GStreamer on newer systems, whose compilers come without it.
RUN rm /usr/lib/*/libnsl.so /usr/lib/*/libnsl.a

# x264 makes the binary GPL.
# Without a registry GStreamer never looks for plugins on the system, whose versions differ.
# videotestsrc is only for the tests.
RUN /opt/meson/bin/meson setup build gstreamer --prefix=/gstreamer --libdir=lib \
        --wrap-mode=nodownload --buildtype=release --default-library=static -Dpkgconfig.relocatable=true \
        --force-fallback-for=glib,libffi,pcre2,zlib,x264,FFmpeg \
        -Dauto_features=disabled -Dtools=disabled -Dgpl=enabled -Dorc=enabled \
        -Dgst-full=enabled -Dgst-full-target-type=static_library \
        -Dgst-full-libraries=gstreamer-app-1.0,gstreamer-audio-1.0,gstreamer-video-1.0 \
        -Dgstreamer:registry=false \
        -Dbase=enabled -Dgood=enabled -Dbad=enabled -Dugly=enabled -Dlibav=enabled \
        -Dcustom_subprojects=gst-pipewire \
        -Dgst-plugins-base:app=enabled \
        -Dgst-plugins-base:audioconvert=enabled \
        -Dgst-plugins-base:audiomixer=enabled \
        -Dgst-plugins-base:audioresample=enabled \
        -Dgst-plugins-base:audiotestsrc=enabled \
        -Dgst-plugins-base:videoconvertscale=enabled \
        -Dgst-plugins-base:videorate=enabled \
        -Dgst-plugins-base:videotestsrc=enabled \
        -Dgst-plugins-good:isomp4=enabled \
        -Dgst-plugins-good:pulse=enabled \
        -Dgst-plugins-good:videocrop=enabled \
        -Dgst-plugins-good:videofilter=enabled \
        -Dgst-plugins-good:wavparse=enabled \
        -Dgst-plugins-bad:nvcodec=enabled \
        -Dgst-plugins-ugly:x264=enabled \
        -DFFmpeg:asm=enabled -DFFmpeg:aac_encoder=enabled -DFFmpeg:h264_decoder=enabled \
        -Dx264:asm=enabled
ARG JOBS
RUN ninja -C build ${JOBS:+-j $JOBS} && /opt/meson/bin/meson install -C build --no-rebuild

# The two libraries that come from the user's system, since they have to fit the sound server and
# PipeWire running there.
# The binary is linked to empty stand-ins for them, so building it needs neither, and a function
# the oldest system lacks fails the build.
RUN for library in pulse pipewire-0.3; do \
        nm -D --defined-only "/usr/lib/$(uname -m)-linux-gnu/lib$library.so" \
            | awk '{ sub(/@.*/, "", $3) } $2 == "T" { print "void " $3 "(void) {}" } \
                $2 ~ /[BD]/ { print "void *" $3 ";" }' | sort -u \
            | gcc -shared -Wl,-soname,"lib$library.so.0" -o "/gstreamer/lib/lib$library.so" -x c - \
        && printf 'Name: lib%s\nDescription: from the system\nVersion: %s\nLibs: -L${pcfiledir}/.. -l%s\n' \
            "$library" "$(pkg-config --modversion "lib$library")" "$library" \
            > "/gstreamer/lib/pkgconfig/lib$library.pc" || exit 1; \
    done

# The licenses of what is linked in, which travel with the binary.
RUN mkdir /gstreamer/licenses \
    && cp /usr/share/common-licenses/GPL-3 /usr/share/common-licenses/LGPL-2.1 /gstreamer/licenses/ \
    && cp pipewire/COPYING /gstreamer/licenses/PipeWire \
    && cd gstreamer/subprojects \
    && cp FFmpeg/LICENSE.md /gstreamer/licenses/FFmpeg \
    && cp x264/COPYING /gstreamer/licenses/x264 \
    && cp orc/COPYING /gstreamer/licenses/orc \
    && cp libffi-*/LICENSE /gstreamer/licenses/libffi \
    && cp pcre2-*/LICENCE.md /gstreamer/licenses/pcre2 \
    && cp zlib-*/LICENSE /gstreamer/licenses/zlib

FROM scratch
COPY --from=build /gstreamer/lib /lib
COPY --from=build /gstreamer/licenses /licenses

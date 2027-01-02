# 66. While recording on NVIDIA, the X11 screen holds only finished pictures

**Status:** accepted · **Date:** 2027-01-02 · **Amends:** what the screen holds while it is read in [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md)

## Context

In an X11 session on NVIDIA, recordings flashed a wrong picture for a frame or a few: the lower windows without the upper ones, or an older picture ([#99](https://github.com/romnn/screenyap/issues/99)).
One recording of two minutes had 200 such flashes.

NVIDIA documents none of this, but the measurements suggest how it happens:

- A compositing manager paints each picture into a second buffer.
  Where its window covers the whole screen, the driver shows the picture by making that buffer the screen.
- For the X server it is the screen as soon as the compositing manager hands it over, while the GPU may still be painting it.
- Nothing makes another program's read wait for the GPU, so the read finds the picture half painted, or the one the buffer held before.

## Decision

- While it records with NVIDIA's driver, screenyap keeps a window of one pixel above the compositing manager's, in the corner of the screen.
  As far as the measurements show, the driver does not swap the buffers of a window that is partly covered: it has the GPU copy each picture to the screen once it is painted, so the screen holds only finished pictures.
- The pixel lies in the X server's composite overlay window, where the compositing manager has its own, and lets clicks through.
- screenyap gives the overlay window back as soon as the pixel is in it, so the compositing manager alone decides how long it lasts.
  The X server removes the overlay window, and the pixel with it, once nobody holds it; held by screenyap, it would cover the desktop after the compositing manager had stopped.
- The pixel belongs to the capture's X connection, so it is gone when the capture ends, however it ends.
- Other drivers get none, since the flashes are known only from this one and the copy costs the GPU time.

Mutter's own screen cast was the alternative: it also works in an X11 session, and without a dialog.
It reads every picture back at the screen's full size, though: on the desktop below, GNOME Shell took 80 % of a core, the desktop fell from 60 to 37 pictures a second, and 16 a second arrived.

## Consequences

This was measured with GNOME Shell 46 and NVIDIA's driver 580 on a 6144×3456 screen, with a small window changing 60 times a second and three levels of load on the GPU.
Of 10,800 pictures 193 were wrong without the pixel, and none of 10,800 with it.
Recordings are as smooth as before and the desktop still shows 60 pictures a second, while the X server takes about a tenth longer.
While a take runs, the GPU copies every picture to the screen, and a very busy GPU might do that late enough to tear the picture on the monitor.
The pixel shows what was there when the take started.

A recording on NVIDIA can still flash:

- with a compositing manager that does not paint in the overlay window, such as xcompmgr;
- after the compositing manager restarts during a take, when the pixel is gone or below its window;
- when a full-screen program draws to the screen itself, which a compositing manager may let it do until the ink window is up.

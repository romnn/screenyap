// One drawing on the overlay: its geometry, how it paints, and what the eraser touches.

import GLib from 'gi://GLib';
import St from 'gi://St';
import Cairo from 'cairo';

// The eraser removes a drawing whose stroke passes within this many logical pixels.
const ERASER_RADIUS = 12;

// How many points along a finished drawing are reported, so screenyap can find the first
// captured frame that shows it.
const SAMPLE_COUNT = 24;

// Room around a stroke's bounds for its width and halo, in logical pixels.
const STROKE_MARGIN = 8;

export class Stroke {
    constructor(shape, start, style) {
        this.shape = shape;
        this.points = [start];
        this.startedUs = GLib.get_monotonic_time();
        this._style = style;
        this.actor = new St.DrawingArea({reactive: false});
        this.actor.connect('repaint', area => this._paint(area));
        this._layout();
    }

    extend(point) {
        if (this.shape === 'rectangle')
            this.points[1] = point;
        else
            this.points.push(point);
        this._layout();
    }

    // The drawing's bounds without the stroke width, in stage coordinates.
    bounds() {
        const xs = this.points.map(([x]) => x);
        const ys = this.points.map(([, y]) => y);
        const x = Math.min(...xs);
        const y = Math.min(...ys);
        return {x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y};
    }

    // The stroke as line segments, a rectangle as its four edges.
    segments() {
        const points = this.shape === 'rectangle' ? this._corners() : this.points;
        if (points.length === 1)
            return [[points[0], points[0]]];
        const segments = [];
        for (let index = 1; index < points.length; index++)
            segments.push([points[index - 1], points[index]]);
        return segments;
    }

    // Points spread evenly along the stroke's length.
    samples() {
        const segments = this.segments();
        const lengths = segments.map(([a, b]) => Math.hypot(b[0] - a[0], b[1] - a[1]));
        const total = lengths.reduce((sum, length) => sum + length, 0);
        if (total === 0) {
            const [[x, y]] = segments[0];
            return [{x, y}];
        }
        const samples = [];
        for (let index = 0; index < SAMPLE_COUNT; index++) {
            let distance = total * (index + 0.5) / SAMPLE_COUNT;
            for (let segment = 0; segment < segments.length; segment++) {
                if (distance <= lengths[segment] || segment === segments.length - 1) {
                    const [a, b] = segments[segment];
                    const t = lengths[segment] === 0 ? 0 : Math.min(distance / lengths[segment], 1);
                    samples.push({x: a[0] + (b[0] - a[0]) * t, y: a[1] + (b[1] - a[1]) * t});
                    break;
                }
                distance -= lengths[segment];
            }
        }
        return samples;
    }

    isEmpty() {
        const {width, height} = this.bounds();
        return this.shape === 'rectangle' && (width < 2 || height < 2);
    }

    // Whether the eraser moving from `from` to `to` touches this stroke.
    touchedBy(from, to) {
        const reach = ERASER_RADIUS + this._style.width / 2;
        return this.segments().some(([a, b]) => segmentDistance(from, to, a, b) <= reach);
    }

    _corners() {
        const [[x0, y0], [x1, y1] = [x0, y0]] = this.points;
        return [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
    }

    // Keeps the drawing area just large enough for the stroke, so a repaint costs only what the
    // stroke covers rather than the whole screen.
    _layout() {
        const {x, y, width, height} = this.bounds();
        this._originX = Math.floor(x) - STROKE_MARGIN;
        this._originY = Math.floor(y) - STROKE_MARGIN;
        this.actor.set_position(this._originX, this._originY);
        this.actor.set_size(Math.ceil(width) + 2 * STROKE_MARGIN + 1, Math.ceil(height) + 2 * STROKE_MARGIN + 1);
        this.actor.queue_repaint();
    }

    _paint(area) {
        const cr = area.get_context();
        cr.setLineCap(Cairo.LineCap.ROUND);
        cr.setLineJoin(Cairo.LineJoin.ROUND);
        const points = this.shape === 'rectangle' ? this._corners() : this.points;
        const [first, ...rest] = points;
        cr.moveTo(first[0] - this._originX, first[1] - this._originY);
        // A single point still draws a dot, because round caps cover a zero-length line.
        for (const [x, y] of rest.length > 0 ? rest : [first])
            cr.lineTo(x - this._originX, y - this._originY);

        // A thin dark halo keeps the ink readable on light and dark backgrounds alike.
        const {color: [red, green, blue], width} = this._style;
        cr.setSourceRGBA(0, 0, 0, 0.45);
        cr.setLineWidth(width + 3);
        cr.strokePreserve();
        cr.setSourceRGBA(red / 255, green / 255, blue / 255, 1);
        cr.setLineWidth(width);
        cr.stroke();
        cr.$dispose();
    }
}

// The shortest distance between the segments `a0`–`a1` and `b0`–`b1`.
function segmentDistance(a0, a1, b0, b1) {
    if (segmentsIntersect(a0, a1, b0, b1))
        return 0;
    return Math.min(
        pointSegmentDistance(a0, b0, b1),
        pointSegmentDistance(a1, b0, b1),
        pointSegmentDistance(b0, a0, a1),
        pointSegmentDistance(b1, a0, a1));
}

function pointSegmentDistance([px, py], [ax, ay], [bx, by]) {
    const dx = bx - ax;
    const dy = by - ay;
    const lengthSquared = dx * dx + dy * dy;
    const t = lengthSquared === 0 ? 0 : Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / lengthSquared));
    return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

function segmentsIntersect(a0, a1, b0, b1) {
    const cross = (o, p, q) => (p[0] - o[0]) * (q[1] - o[1]) - (p[1] - o[1]) * (q[0] - o[0]);
    const d1 = cross(b0, b1, a0);
    const d2 = cross(b0, b1, a1);
    const d3 = cross(a0, a1, b0);
    const d4 = cross(a0, a1, b1);
    return ((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) && ((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0));
}

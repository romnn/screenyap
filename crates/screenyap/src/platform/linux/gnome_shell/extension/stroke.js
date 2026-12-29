// One drawing on the overlay: its geometry, how it paints, and what the eraser touches.

import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import St from 'gi://St';
import Cairo from 'cairo';

// The eraser removes a drawing whose stroke passes within this many logical pixels.
const ERASER_RADIUS = 12;

// How many points along a finished drawing are reported, so screenyap can find a captured frame
// that shows it to its end, as in screenyap's own strokes (`drawing/stroke.rs`).
const SAMPLE_COUNT = 240;

// A drawing is painted in square tiles of this many logical pixels, on a grid fixed to the
// stage.
// An St.DrawingArea re-rasterizes all of itself on every repaint, so a motion repaints only the
// tiles its new segment touches, and its work grows only with what was drawn in those tiles.
// Each tile keeps a bitmap and a texture as long as the drawing, so a dot costs a whole tile.
const TILE_SIZE = 64;

// The dark halo under the ink keeps it readable on light and dark backgrounds alike.
const HALO_ALPHA = 0.45;
const HALO_EXTRA_WIDTH = 3;

export class Stroke {
    constructor(shape, start, style) {
        this.shape = shape;
        this.points = [start];
        this.startedUs = GLib.get_monotonic_time();
        this._style = style;
        this._tiles = new Map();
        this.actor = new Clutter.Actor();
        this._draw(this.segments());
    }

    extend(point) {
        // A release where the last motion ended changes nothing.
        const [lastX, lastY] = this.points.at(-1);
        if (point[0] === lastX && point[1] === lastY)
            return;
        this.points.push(point);
        if (this.shape === 'rectangle')
            this._redraw();
        else
            this._draw([this.points.slice(-2)]);
    }

    // Makes this a drawing of `shape` from where it started to where it is now.
    reshape(shape) {
        this.shape = shape;
        this._redraw();
    }

    // The drawing's bounds without the stroke width, in stage coordinates.
    bounds() {
        const points = this._outline();
        const xs = points.map(([x]) => x);
        const ys = points.map(([, y]) => y);
        const x = Math.min(...xs);
        const y = Math.min(...ys);
        return {x, y, width: Math.max(...xs) - x, height: Math.max(...ys) - y};
    }

    // The stroke as line segments, a rectangle as its four edges.
    segments() {
        const points = this._outline();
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

    // The points the ink runs through: the pointer's path, or the outline of the rectangle
    // between its first and last point.
    _outline() {
        if (this.shape !== 'rectangle')
            return this.points;
        const [[x0, y0], [x1, y1]] = [this.points[0], this.points.at(-1)];
        return [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
    }

    // Draws every segment afresh, with the tiles under the old ones.
    _redraw() {
        for (const tile of this._tiles.values())
            tile.segments = [];
        this._draw(this.segments(), new Set(this._tiles.values()));
    }

    // Adds `segments` to the tiles they touch and repaints those tiles and the `stale` ones.
    _draw(segments, stale = new Set()) {
        // Half the halo's width, and a pixel for its antialiased edge.
        const reach = (this._style.width + HALO_EXTRA_WIDTH) / 2 + 1;
        for (const segment of segments) {
            const xs = segment.map(([x]) => x);
            const ys = segment.map(([, y]) => y);
            const [left, right] = [Math.min(...xs) - reach, Math.max(...xs) + reach].map(tileIndex);
            const [top, bottom] = [Math.min(...ys) - reach, Math.max(...ys) + reach].map(tileIndex);
            for (let column = left; column <= right; column++) {
                for (let row = top; row <= bottom; row++) {
                    if (!touchesTile(segment, column, row, reach))
                        continue;
                    const key = `${column},${row}`;
                    let tile = this._tiles.get(key);
                    if (!tile) {
                        tile = new Tile(key, column, row, this._style);
                        this._tiles.set(key, tile);
                        this.actor.add_child(tile.area);
                    }
                    tile.segments.push(segment);
                    stale.add(tile);
                }
            }
        }
        for (const tile of stale) {
            if (tile.segments.length > 0) {
                tile.area.queue_repaint();
            } else {
                tile.area.destroy();
                this._tiles.delete(tile.key);
            }
        }
    }
}

// One square of a drawing, painting the segments that touch it.
class Tile {
    constructor(key, column, row, style) {
        this.key = key;
        this.column = column;
        this.row = row;
        this.segments = [];
        this._style = style;
        this.area = new St.DrawingArea({
            reactive: false,
            x: column * TILE_SIZE,
            y: row * TILE_SIZE,
            width: TILE_SIZE,
            height: TILE_SIZE,
        });
        this.area.connect('repaint', area => this._paint(area));
    }

    _paint(area) {
        const cr = area.get_context();
        cr.setLineCap(Cairo.LineCap.ROUND);
        cr.setLineJoin(Cairo.LineJoin.ROUND);
        cr.translate(-this.column * TILE_SIZE, -this.row * TILE_SIZE);
        // Segments that continue one another are joined into one line, and a segment that
        // starts elsewhere starts a new one; a single point is a zero-length line, drawn as a dot.
        let end = null;
        for (const [start, next] of this.segments) {
            if (start !== end)
                cr.moveTo(...start);
            cr.lineTo(...next);
            end = next;
        }
        // One stroke fills the union of all the lines, so overlaps are no darker.
        const {color: [red, green, blue], width} = this._style;
        cr.setSourceRGBA(0, 0, 0, HALO_ALPHA);
        cr.setLineWidth(width + HALO_EXTRA_WIDTH);
        cr.strokePreserve();
        cr.setSourceRGBA(red / 255, green / 255, blue / 255, 1);
        cr.setLineWidth(width);
        cr.stroke();
        cr.$dispose();
    }
}

function tileIndex(coordinate) {
    return Math.floor(coordinate / TILE_SIZE);
}

// Whether `segment`, drawn `reach` wide on each side, touches the tile at `column` and `row`.
function touchesTile(segment, column, row, reach) {
    const [x, y] = [column * TILE_SIZE, row * TILE_SIZE];
    const [start, end] = segment;
    const [startX, startY] = start;
    if (startX >= x && startX < x + TILE_SIZE && startY >= y && startY < y + TILE_SIZE)
        return true;
    // A segment that starts outside the tile touches it only by coming within reach of an edge.
    const corners = [[x, y], [x + TILE_SIZE, y], [x + TILE_SIZE, y + TILE_SIZE], [x, y + TILE_SIZE]];
    return corners.some((corner, index) =>
        segmentDistance(start, end, corner, corners[(index + 1) % 4]) <= reach);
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

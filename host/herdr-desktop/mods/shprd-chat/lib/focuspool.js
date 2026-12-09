// A pool of focus handles made outside render.
//
// Herdr refuses `cx.focus_handle()` while a view renders ("cx.focus_handle()
// cannot run during render"). A view that needs a handle per row (a keyboard
// reachable control on each message) makes them here instead: in `init` and in
// event handlers, then reads them by slot while rendering. A slot past the pool
// reads `null` (the row is hover-only until the next event tops the pool up).
//
// Shared: the source is `mods/lib/focuspool.js`; `bin/sync-shared` copies it
// into every mod folder as `lib/focuspool.js`. Edit the source, never a copy.

/** The most slots a pool grows to, so a very long thread cannot make unbounded handles. */
export const POOL_CAP = 600;

export class FocusPool {
  /**
   * @param {() => any} make makes one focus handle (`() => cx.focus_handle()`); called only from `ensure`
   * @param {number} lanes how many handles each slot holds (a row and its control: 2)
   */
  constructor(make, lanes = 1) {
    this.make = make;
    this.lanes = Array.from({ length: lanes }, () => []);
  }

  /** How many slots exist. */
  get size() {
    return this.lanes[0].length;
  }

  /** Grows the pool to at least `count` slots (never past `POOL_CAP`); never shrinks. Not for render. */
  ensure(count) {
    const want = Math.min(Math.max(0, count | 0), POOL_CAP);
    while (this.size < want) for (const lane of this.lanes) lane.push(this.make());
  }

  /**
   * Grows the pool for every slot a view can show: at least `floor`, or `held`
   * when more are held. Called wherever the held items change, never from render.
   */
  sync(floor, held) {
    this.ensure(Math.max(floor, Math.min(held, POOL_CAP)));
  }

  /** The handle at `slot` in `lane`, or null when the pool has not grown that far. Safe in render. */
  get(slot, lane = 0) {
    return this.lanes[lane]?.[slot] ?? null;
  }
}

// Lu runtime for JavaScript, embedded into every program lu compiles to
// JavaScript. It runs in browsers and in Node.
//
// Values: `int` is a number (exact up to 2^53 - 1), `str` a string whose
// lengths and offsets are counted in UTF-8 bytes, lists are arrays, maps are
// `Map`s, `none` is `null`, a result is `{ok, v}` or `{ok, e}`, an `Error`
// is `{message}`. Copy structs are never changed in place: assigning a field
// makes a new object, so copies can share one.
//
// Tasks are generators run by the scheduler below, one at a time. A task
// runs until it waits: it yields, and whatever wakes it puts it back in the
// ready queue with the value its wait returns.

const $node = typeof process !== "undefined" && !!(process.versions && process.versions.node);

// ------------------------------------------------------------------ panics

class $Panic {
    constructor(message, site, note) {
        this.message = message;
        this.site = site;
        // Where a `wait()` or a `scope` passed a panic of a task on (lines of text), or "".
        this.note = note || "";
        // A task that was cancelled ends with one of these (SPEC §9, "Cancellation"):
        // it is not a failure, so nobody reports it.
        this.cancelled = false;
    }
}

class $Exit {
    constructor(code) {
        this.code = code;
    }
}

function $panic(message, site) {
    throw new $Panic(message, site);
}

// Whether `e` ends the program without running deferred statements: a panic in
// `main` aborts, and `os.exit` leaves at once. A panic in a task unwinds it.
function $aborts(e) {
    if (e instanceof $Exit) return true;
    return ($cur === null || $cur === $mainTask) && (e instanceof $Panic || e instanceof RangeError);
}

// A deferred statement panicked while the task was already unwinding from
// `first`: as in native code, the program ends there with both.
function $double(e, first) {
    if (!(e instanceof $Panic && first instanceof $Panic)) return e;
    $err_out($panic_text("panic", e) + `\n  while unwinding from: ${first.message}` + (first.site ? `\n    at ${first.site}` : ""));
    $end(101);
    return new $Exit(101);
}

// --------------------------------------------------------------------- output

let $line = ""; // what io.write wrote since the last line break, in the browser

function $out(text) {
    if ($node) {
        process.stdout.write(text);
        return;
    }
    const lines = ($line + text).split("\n");
    $line = lines.pop();
    for (const l of lines) console.log(l);
}

function $err_out(text) {
    if ($node) {
        process.stderr.write(text + "\n");
    } else {
        console.error(text);
    }
}

function $print(s) {
    $out(s + "\n");
}

// A `Duration` (milliseconds) in the largest exact units: `1m30s`, `250ms`, `0s`.
function $duration_str(ms) {
    if (ms === 0) {
        return "0s";
    }
    let m = Math.abs(ms);
    let out = ms < 0 ? "-" : "";
    for (const [unit, name] of [[3600000, "h"], [60000, "m"], [1000, "s"], [1, "ms"]]) {
        const k = Math.floor(m / unit);
        m -= k * unit;
        if (k > 0) {
            out += k + name;
        }
    }
    return out;
}

// -------------------------------------------------------------------- integers

const $MAX = Number.MAX_SAFE_INTEGER;

function $overflow(site) {
    $panic("integer overflow", site);
}

function $add(a, b, site) {
    const r = a + b;
    return r <= $MAX && r >= -$MAX ? r : $overflow(site);
}

function $sub(a, b, site) {
    const r = a - b;
    return r <= $MAX && r >= -$MAX ? r : $overflow(site);
}

function $mul(a, b, site) {
    const r = a * b;
    if (r <= $MAX && r >= -$MAX) return r === 0 ? 0 : r; // no -0
    return $overflow(site);
}

function $div(a, b, site) {
    if (b === 0) $panic("division by zero", site);
    const r = Math.trunc(a / b);
    return r === 0 ? 0 : r;
}

function $rem(a, b, site) {
    if (b === 0) $panic("division by zero", site);
    const r = a % b;
    return r === 0 ? 0 : r;
}

function $neg(a) {
    return a === 0 ? 0 : -a;
}

function $ichk(r, min, max, site) {
    if (r < min || r > max) $overflow(site);
    return r === 0 ? 0 : r;
}
function $iadd(a, b, min, max, site) { return $ichk(a + b, min, max, site); }
function $isub(a, b, min, max, site) { return $ichk(a - b, min, max, site); }
function $imul(a, b, min, max, site) { return $ichk(a * b, min, max, site); }
function $idiv(a, b, min, max, site) {
    if (b === 0) $panic("division by zero", site);
    return $ichk(Math.trunc(a / b), min, max, site);
}
function $irem(a, b, site) {
    if (b === 0) $panic("division by zero", site);
    const r = a % b;
    return r === 0 ? 0 : r;
}
function $ineg(a, min, max, site) { return $ichk(-a, min, max, site); }

// The exact result `bv` (a BigInt) wrapped to the width of the type; past
// 2^53 a number would lose digits, so that is an overflow (SPEC §11).
function $wrapped(bv, bits, signed, site) {
    const r = Number(signed ? BigInt.asIntN(bits, bv) : BigInt.asUintN(bits, bv));
    return Number.isSafeInteger(r) ? r : $overflow(site);
}
function $wrap_bits(v, bits, signed, site) {
    return $wrapped(BigInt(v), bits, signed, site);
}
function $wadd(a, b, bits, signed, site) { return $wrapped(BigInt(a) + BigInt(b), bits, signed, site); }
function $wsub(a, b, bits, signed, site) { return $wrapped(BigInt(a) - BigInt(b), bits, signed, site); }
function $wmul(a, b, bits, signed, site) { return $wrapped(BigInt(a) * BigInt(b), bits, signed, site); }

// `float as <int>`: truncates toward zero; NaN, infinity and a result outside
// the type panic, as in native code.
function $ftoi(v, bits, signed, name, site) {
    const t = Math.trunc(v);
    const low = signed ? -(2 ** (bits - 1)) : 0;
    const high = 2 ** (signed ? bits - 1 : bits);
    if (!(t >= low && t < high)) $panic("cast of NaN, infinity or an out-of-range value to `" + name + "`", site);
    if (!Number.isSafeInteger(t)) $overflow(site);
    return t === 0 ? 0 : t;
}
function $to_rune(code, site) {
    if (code < 0 || code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff)) $panic("as rune: not a Unicode code point", site);
    return code;
}

function $fstr(v) {
    if (Number.isNaN(v)) return "NaN";
    if (v === Infinity) return "Inf";
    if (v === -Infinity) return "-Inf";
    if (v === 0) return "0";
    return $fmt_g(v, 15);
}
function $f32str(v) {
    if (Number.isNaN(v)) return "NaN";
    if (v === Infinity) return "Inf";
    if (v === -Infinity) return "-Inf";
    if (v === 0) return "0";
    return $fmt_g(Math.fround(v), 7);
}
// `%.<precision>g` of C, for a finite nonzero number: JavaScript's own
// formats switch to an exponent elsewhere and round halves away from zero.
function $fmt_g(v, precision) {
    const parts = Math.abs(v).toExponential(100).split("e");
    const all = parts[0].replace(".", "");
    let exp = Number(parts[1]);
    let head = BigInt(all.slice(0, precision));
    const rest = all.slice(precision);
    // Round half to even, on the exact digits of the binary value.
    if (rest[0] > "5" || (rest[0] === "5" && (/[1-9]/.test(rest.slice(1)) || head % 2n === 1n))) head += 1n;
    let digits = head.toString();
    if (digits.length > precision) {
        exp += 1;
        digits = digits.slice(0, precision);
    }
    const sign = v < 0 ? "-" : "";
    const dot = (int, frac) => {
        const kept = frac.replace(/0+$/, "");
        return kept ? int + "." + kept : int;
    };
    if (exp < -4 || exp >= precision) {
        const e = String(Math.abs(exp)).padStart(2, "0");
        return sign + dot(digits[0], digits.slice(1)) + "e" + (exp < 0 ? "-" : "+") + e;
    }
    if (exp >= 0) return sign + dot(digits.slice(0, exp + 1), digits.slice(exp + 1));
    return sign + dot("0", "0".repeat(-exp - 1) + digits);
}
function $jenc_f(v, f32) {
    if (!Number.isFinite(v)) return "null";
    return f32 ? $f32str(v) : $fstr(v);
}

// A decimal number only, as `lu_str_parse_float`: none for spaces, hexadecimal,
// `inf`, `nan`, an overflow, or a nonzero number that is zero as a float.
function $parse_float(s) {
    if (s.length > 128 || !/^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$/.test(s)) return null;
    const v = Number(s);
    if (!Number.isFinite(v) || (v === 0 && /^[^eE]*[1-9]/.test(s))) return null;
    return v;
}
function $str_bytes(s) {
    return Array.from($enc.encode(s));
}
function $str_runes(s) {
    const out = [];
    for (const ch of s) out.push(ch.codePointAt(0));
    return out;
}
const $dec_fatal = new TextDecoder("utf-8", { fatal: true });
function $bytes_to_str(arr) {
    try {
        return $ok($dec_fatal.decode(new Uint8Array(arr)));
    } catch (_) {
        return $fail($error("invalid UTF-8"));
    }
}
function $lslice(arr, start, end, dup, site) {
    if (start < 0 || end < start || end > arr.length) $panic("slice out of bounds", site);
    const out = arr.slice(start, end);
    return dup ? out.map(dup) : out;
}

// --------------------------------------------------------------------- strings
// Offsets are UTF-8 bytes, as in native code. ASCII strings need no
// conversion; for the others, the last string's bytes are kept.

const $enc = new TextEncoder();
const $dec = new TextDecoder();
// What is known about the last strings used: whether each is ASCII, and its
// bytes once needed. A string is found by identity, which is quick.
const $cache = [];
let $entry = { s: null, ascii: true, bytes: null };

function $ascii(s) {
    for (let i = 0; i < s.length; i++) {
        if (s.charCodeAt(i) > 0x7f) return false;
    }
    return true;
}

function $prep(s) {
    if ($entry.s === s) return $entry;
    for (const e of $cache) {
        if (e.s === s) {
            $entry = e;
            return e;
        }
    }
    $entry = { s, ascii: $ascii(s), bytes: null };
    $cache.unshift($entry);
    if ($cache.length > 4) $cache.pop();
    return $entry;
}

function $bytes(s) {
    const e = $prep(s);
    if (e.bytes === null) e.bytes = $enc.encode(s);
    return e.bytes;
}

function $len(s) {
    if (s.length < 32) return $len_scan(s);
    return $prep(s).ascii ? s.length : $bytes(s).length;
}

function $len_scan(s) {
    let n = 0;
    for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        if (c < 0x80) n += 1;
        else if (c < 0x800) n += 2;
        else if (c >= 0xd800 && c < 0xdc00) {
            n += 4;
            i++;
        } else n += 3;
    }
    return n;
}

function $index_panic(i, len, site) {
    $panic(`index out of bounds: the index is ${i} but the length is ${len}`, site);
}

function $byte(s, i, site) {
    if ($prep(s).ascii) {
        if (i < 0 || i >= s.length) $index_panic(i, s.length, site);
        return s.charCodeAt(i);
    }
    const b = $bytes(s);
    if (i < 0 || i >= b.length) $index_panic(i, b.length, site);
    return b[i];
}

function $slice(s, start, end, site) {
    if ($prep(s).ascii) {
        if (start < 0 || end < start || end > s.length) {
            $panic(`slice ${start}..${end} out of bounds for a string of length ${s.length}`, site);
        }
        return s.substring(start, end);
    }
    const b = $bytes(s);
    if (start < 0 || end < start || end > b.length) {
        $panic(`slice ${start}..${end} out of bounds for a string of length ${b.length}`, site);
    }
    const boundary = (i) => i === 0 || i === b.length || (b[i] & 0xc0) !== 0x80;
    if (!boundary(start) || !boundary(end)) $panic("slice does not fall on a character boundary", site);
    return $dec.decode(b.subarray(start, end));
}

function $find(s, needle) {
    const i = s.indexOf(needle);
    if (i <= 0) return i < 0 ? null : 0;
    return $prep(s).ascii ? i : $len_scan(s.substring(0, i));
}

function $space(c) {
    return c === 32 || c === 9 || c === 10 || c === 13 || c === 11 || c === 12;
}

function $trim(s) {
    let start = 0;
    let end = s.length;
    while (start < end && $space(s.charCodeAt(start))) start++;
    while (end > start && $space(s.charCodeAt(end - 1))) end--;
    return s.substring(start, end);
}

function $repeat(s, n, site) {
    if (n < 0) $panic("repeat count is negative", site);
    if (s.length === 0) return s;
    const total = $len(s) * n;
    if (total > $MAX) $overflow(site);
    if (total > 0x1fffffe8) $panic("repeat: the string would be too long", site);
    return s.repeat(n);
}

function $split(s, sep, site) {
    if (sep.length === 0) $panic("split: the separator is empty", site);
    return s.split(sep);
}

function $parse_int(s) {
    if (!/^-?[0-9]+$/.test(s)) return null;
    const v = Number(s);
    return Number.isSafeInteger(v) ? (v === 0 ? 0 : v) : null;
}

function $chr(code, site) {
    if (code < 0 || code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff)) $panic("chr: not a Unicode code point", site);
    return String.fromCodePoint(code);
}

// Compares like UTF-8 bytes: by code point.
function $scmp(a, b) {
    const n = Math.min(a.length, b.length);
    for (let i = 0; i < n; i++) {
        const x = a.charCodeAt(i);
        const y = b.charCodeAt(i);
        if (x === y) continue;
        // A surrogate (above U+FFFF) sorts after every other code unit.
        const sx = x >= 0xd800 && x < 0xe000;
        const sy = y >= 0xd800 && y < 0xe000;
        if (sx !== sy) return sx ? 1 : -1;
        return x < y ? -1 : 1;
    }
    return a.length - b.length;
}

function $task_key_set(key) {
    if ($cur) $cur.key = key;
}

let $nonce_count = 0;

function $nonce() {
    $nonce_count += 1;
    return Date.now().toString(16) + Math.floor(Math.random() * 0xffffffff).toString(16) + "-" + $nonce_count.toString(16);
}

function $task_key() {
    return $cur ? $cur.key : "";
}

// The tasks of a test (`lu test`, SPEC §13). The runner gives the task of a test its number
// (its index plus one), the tasks it spawns inherit it, and the panic of one that nobody
// observes is kept for the runner: `$test_panic` takes it when the test is over, and a panic
// that comes later stays in `$test_notes` for `$test_late_tag`. JavaScript has no drops, so a
// task with a handle that nobody waited for counts as unobserved from the moment it ends.
const $test_notes = [];
const $test_counts = new Map();

function $test_live_add(tag, d) {
    $test_counts.set(tag, ($test_counts.get(tag) || 0) + d);
}

function $test_enter(tag) {
    if ($cur) $cur.test = tag;
}

function $test_live(tag) {
    return $test_counts.get(tag) || 0;
}

function $task_panic_message(p) {
    return "task panicked: " + p.message + (p.site ? " (at " + p.site + ")" : "");
}

function $test_panic(tag) {
    let first = "";
    let have = false;
    for (let i = 0; i < $test_notes.length; ) {
        if ($test_notes[i].tag !== tag) {
            i++;
            continue;
        }
        if (!have) {
            first = $test_notes[i].msg;
            have = true;
        }
        $test_notes.splice(i, 1);
    }
    for (const u of $unseen) {
        if (u.test === tag && u.panic) {
            const p = $take_panic(u);
            if (!have) {
                first = $task_panic_message(p);
                have = true;
            }
        }
    }
    return first;
}

function $test_late_tag() {
    if ($test_notes.length > 0) return $test_notes[0].tag;
    for (const u of $unseen) {
        if (u.test && u.panic) return u.test;
    }
    return 0;
}

function $lower(s) {
    return s.replace(/[A-Z]+/g, (m) => m.toLowerCase());
}

function $percent_decode(s) {
    const b = $enc.encode(s);
    const out = [];
    const hex = (c) => (c >= 48 && c <= 57 ? c - 48 : c >= 97 && c <= 102 ? c - 87 : c >= 65 && c <= 70 ? c - 55 : -1);
    for (let i = 0; i < b.length; i++) {
        if (b[i] === 37 && i + 2 < b.length && hex(b[i + 1]) >= 0 && hex(b[i + 2]) >= 0) {
            out.push(hex(b[i + 1]) * 16 + hex(b[i + 2]));
            i += 2;
        } else if (b[i] === 43) {
            out.push(32);
        } else {
            out.push(b[i]);
        }
    }
    return $dec.decode(new Uint8Array(out));
}

// ------------------------------------------------------------ lists and values

function $at(a, i, site) {
    if (i < 0 || i >= a.length) $index_panic(i, a.length, site);
    return a[i];
}

function $set_at(a, i, v, site) {
    if (i < 0 || i >= a.length) $index_panic(i, a.length, site);
    a[i] = v;
}

const $OK = { ok: true, v: undefined };

function $ok(v) {
    return { ok: true, v };
}

function $fail(e) {
    return { ok: false, e };
}

function $error(message) {
    return { message };
}

// `xs.map(f)` and the other list methods that call a function.
function* $lmap(a, f) {
    const out = [];
    for (let i = 0; i < a.length; i++) out.push(yield* f(a[i]));
    return out;
}

function* $lfilter(a, f, copy) {
    const out = [];
    for (let i = 0; i < a.length; i++) {
        if (yield* f(a[i])) out.push(copy(a[i]));
    }
    return out;
}

// The index of the first item for which `f` is true, or -1.
function* $lfind(a, f) {
    for (let i = 0; i < a.length; i++) {
        if (yield* f(a[i])) return i;
    }
    return -1;
}

function* $lany(a, f) {
    for (let i = 0; i < a.length; i++) {
        if (yield* f(a[i])) return true;
    }
    return false;
}

function* $lall(a, f) {
    for (let i = 0; i < a.length; i++) {
        if (!(yield* f(a[i]))) return false;
    }
    return true;
}

function $keys(m) {
    return Array.from(m.keys());
}

// ------------------------------------------------------------------- scheduler

class $Task {
    constructor(gen, caps, key, budget, test) {
        this.gen = gen;
        this.caps = caps;
        // The test (`lu test`) the task belongs to: a task starts with its spawner's. 0 is none.
        this.test = test || 0;
        this.counted = 0;
        // The budgets the task runs within (`scope(...)`): a task starts with its spawner's.
        this.budget = budget || null;
        // The key of the tool call the task runs (`durable.key()`): a task starts with its spawner's.
        this.key = key || "";
        this.done = false;
        this.result = undefined;
        this.resume = undefined;
        this.waiters = [];
        // The panic that ended the task, until someone observes it (`wait`, `join`, the
        // scope the task belongs to) or it is reported.
        this.panic = null;
        // Spawned inside a `scope`: the scope sees its panic.
        this.scoped = false;
        // Spawned as a statement: there is no handle, so nobody can wait for it.
        this.detached = false;
        // Spawned as a statement of a `scope`: its panic cancels the scope's other tasks.
        this.failfast = false;
        // Its cancellation token (`main` has none and cannot be cancelled), and the one tasks
        // spawned now hang from: the innermost open scope's, else its own.
        this.tok = null;
        this.cur = null;
        // Above 0 while it runs the function of `Mutex.with`: no cancellation point fires.
        this.mask = 0;
        // Parked in a wait that a cancel can end, and what takes it out of that wait.
        this.parked = false;
        this.unpark = null;
    }
}

// ------------------------------------------------------------------ cancellation
// A token is `{flag, parent, deadline, timer}`: a task or a `scope`. A task is cancelled
// when its token or one of its parents is (flag: 1 asked, 2 a task of the scope panicked,
// 3 the code of the scope panicked, 4 the time budget ran out). It stops at the next
// wait it makes (or `task.check()`), by a panic with `cancelled` set.

const $CANCEL = { cancel: true };
const $WHY = ["", "", ": a task of its scope panicked", ": the code of its scope panicked", ": the budget ran out of time"];
// The tasks that wait where a cancel can end the wait.
const $parked = new Set();

function $tok(parent) {
    return { flag: 0, parent, deadline: 0, timer: undefined };
}

// Why `t` is cancelled, or 0.
function $why(t) {
    for (let k = t ? t.tok : null; k; k = k.parent) {
        if (k.flag) return k.flag;
        if (k.deadline && Date.now() >= k.deadline) return 4;
    }
    return 0;
}

// Like `$why`, but 0 while the task is masked (inside `Mutex.with`).
function $due(t) {
    return t && t.mask > 0 ? 0 : $why(t);
}

function $cancel_panic(reason) {
    const p = new $Panic("task cancelled" + $WHY[reason || 1], "", "");
    p.cancelled = true;
    return p;
}

// A cancellation point that waits for nothing.
function $check() {
    const r = $due($cur);
    if (r) throw $cancel_panic(r);
}

function $cancelled() {
    return $why($cur) !== 0;
}

// The running task waits where `undo` can take it out.
function $park(undo) {
    const t = $cur;
    t.parked = true;
    t.unpark = undo;
    $parked.add(t);
}

// Asks the tasks under `tok` to stop: those that wait are woken with `$CANCEL`.
function $fire(tok, reason) {
    if (tok.flag) return;
    tok.flag = reason;
    for (const t of Array.from($parked)) {
        if (!t.parked || t.mask > 0) continue;
        for (let k = t.tok; k; k = k.parent) {
            if (k === tok) {
                const undo = t.unpark;
                $wake(t, $CANCEL);
                if (undo) undo();
                break;
            }
        }
    }
}

// `t.cancel()`.
function $cancel(t) {
    if (t.tok) $fire(t.tok, 1);
}

function $mask(n) {
    if ($cur) $cur.mask += n;
}

// A `scope` opens: the tasks spawned from now on hang from its token. It is the array
// of its tasks, with the token and the one that was current before.
function $scope_open() {
    const tasks = [];
    tasks.prev = $cur.cur;
    tasks.tok = $tok($cur.cur);
    $cur.cur = tasks.tok;
    return tasks;
}

// Tasks that panicked, are not in a scope and may still be waited for, in the order
// they ended. What is left when `main` returns is reported then (JavaScript has no
// drops to say when a handle is gone).
const $unseen = new Set();
// Panics reported without anyone to receive them: the program then ends with 101.
let $unobserved = 0;

let $cur = null;
let $readyQ = [];
let $readyHead = 0;
let $running = false;
let $ended = false;
let $mainTask = null;
let $mainFallible = false;
// Tasks waiting for something outside the program (a timer, the network):
// while there are none, a program whose tasks all wait is deadlocked.
let $pending = 0;
// Set once the page has event handlers: they can always wake a task.
let $live = false;

function $wake(t, v) {
    if (t.parked) {
        t.parked = false;
        t.unpark = null;
        $parked.delete(t);
    }
    t.resume = v;
    $readyQ.push(t);
    $kick();
}

function $kick() {
    if (!$running && !$ended) $loop();
}

function $spawn(body, scope) {
    const t = new $Task(body(), $cur ? $cur.caps : null, $cur ? $cur.key : "", $cur ? $cur.budget : null, $cur ? $cur.test : 0);
    if ($cur) {
        // The token of the task hangs from the innermost scope's, else its spawner's.
        t.tok = $tok($cur.cur);
        t.cur = t.tok;
    }
    // The count is by the test the task started under: the task of a test enters it later.
    t.counted = t.test;
    if (t.counted) $test_live_add(t.counted, 1);
    if (scope) {
        scope.push(t);
        t.scoped = true;
    }
    $readyQ.push(t);
    return t;
}

// `spawn { ... }` as a statement: its handle is dropped at once.
function $spawn_detached(body, scope) {
    const t = $spawn(body, scope);
    if (!scope) t.detached = true;
    else t.failfast = true;
    return t;
}

function $loop() {
    $running = true;
    try {
        while ($readyHead < $readyQ.length && !$ended) {
            const t = $readyQ[$readyHead++];
            if ($readyHead > 1024 && $readyHead * 2 > $readyQ.length) {
                $readyQ = $readyQ.slice($readyHead);
                $readyHead = 0;
            }
            $cur = t;
            const v = t.resume;
            t.resume = undefined;
            let r;
            try {
                r = t.gen.next(v);
            } catch (e) {
                // A panic ends the task it happens in; `main`'s ends the program.
                if (e instanceof $Panic && t !== $mainTask) {
                    e.test = t.test;
                    t.panic = e;
                    // A task spawned as a statement of a scope: its panic stops the others.
                    if (t.failfast && !e.cancelled && t.tok && t.tok.parent) $fire(t.tok.parent, 2);
                    $finish(t, undefined);
                    continue;
                }
                $crash(e);
                return;
            }
            if (r.done) $finish(t, r.value);
        }
    } finally {
        $running = false;
        $cur = null;
    }
    if (!$ended && $mainTask && !$mainTask.done && $pending === 0 && !$live) {
        $err_out("fatal: all tasks are asleep: deadlock");
        $end(101);
    }
}

function $finish(t, v) {
    t.done = true;
    t.result = v;
    const waited = t.waiters.length > 0;
    for (const w of t.waiters) $wake(w, undefined);
    t.waiters = [];
    // (A cancelled task is not a failure nobody saw: it is silent.)
    if (t.panic && !t.panic.cancelled && !t.scoped && !waited) {
        // Nobody waits for it now: a task with no handle is reported at once, and one
        // with a handle if nobody has waited for it by the time `main` returns.
        if (t.detached) {
            $report(t.panic);
            t.panic = null;
        } else {
            $unseen.add(t);
        }
    }
    if (t.counted) $test_live_add(t.counted, -1);
    if (t === $mainTask) {
        // The handles of `main` died before it returned (or failed): what nobody saw is reported.
        for (const u of $unseen) {
            if (u.panic) $report(u.panic);
        }
        $unseen.clear();
        if ($mainFallible && !v.ok) {
            $err_out("error: " + v.e.message);
            $end(1);
        } else {
            $end($unobserved > 0 ? 101 : 0);
        }
    }
}

function $panic_text(head, p) {
    return `${head}: ${p.message}` + (p.site ? `\n  at ${p.site}` : "") + (p.note ? `\n  ${p.note}` : "");
}

// A panic nobody can observe any more: said on stderr, and the program ends with 101.
function $report(p) {
    if (p.test) {
        // A task of a test: the panic fails that test (see `$test_panic`).
        $test_notes.push({ tag: p.test, msg: $task_panic_message(p) });
        return;
    }
    $err_out($panic_text("panic in task", p));
    $unobserved++;
}

// The panic of a task that someone observes: it is theirs now.
function $take_panic(t) {
    const p = t.panic;
    t.panic = null;
    $unseen.delete(t);
    return p;
}

// What a `wait()` or a scope that passes the panic of a task on throws in the waiter.
function $rethrow(p, where, in_scope) {
    const at = (in_scope ? "in a task of the scope that ended at " : "in a task waited for at ") + where;
    const q = new $Panic(p.message, p.site, p.note ? p.note + "\n  " + at : at);
    // A waiter that is cancelled too stays cancelled (its child stopped because of it).
    if (p.cancelled && $cancelled()) q.cancelled = true;
    return q;
}

function $crash(e) {
    if (e instanceof $Exit) {
        $end(e.code);
    } else if (e instanceof $Panic) {
        $err_out($panic_text("panic", e));
        $end(101);
    } else if (e instanceof RangeError && /call stack/.test(e.message)) {
        $err_out("fatal: stack overflow");
        $end(101);
    } else {
        $err_out("fatal: " + (e && e.stack ? e.stack : e));
        $end(101);
    }
}

function $end(code) {
    if ($ended) return;
    $ended = true;
    if (!$node) {
        if ($line !== "") console.log($line);
        return;
    }
    // Once everything written is out, whatever else is pending.
    process.stdout.write("", () => process.stderr.write("", () => process.exit(code)));
}

// Runs the program: `entry` is a generator function.
function $main(entry, fallible) {
    $mainFallible = fallible;
    $mainTask = $spawn(entry, null);
    $kick();
}

// --------------------------------------------------------------------- waiting

// With `cancellable` (`wait`, `join`), a task that was cancelled before the awaited one
// ended leaves by a panic; the end of a `scope` is not a cancellation point.
function* $task_done(t, cancellable) {
    if (!t.done) {
        const me = $cur;
        if (cancellable) $check();
        t.waiters.push(me);
        if (cancellable) $park(() => t.waiters.splice(t.waiters.indexOf(me), 1));
        const v = yield;
        if (v === $CANCEL) throw $cancel_panic($why(me));
    }
}

// `t.wait()`: a task that panicked passes its panic on to the waiter.
function* $wait(t, site) {
    yield* $task_done(t, true);
    if (t.panic) throw $rethrow($take_panic(t), site, false);
    return t.result;
}

// `t.join()`: the panic of the task as an error.
function* $join(t) {
    yield* $task_done(t, true);
    if (t.panic) {
        const p = $take_panic(t);
        if (p.cancelled) return $fail($error(p.message));
        return $fail($error("task panicked: " + p.message + (p.site ? " (at " + p.site + ")" : "")));
    }
    return $ok(t.result);
}

// Waits for every task of a scope. Gives the first panic (in the order the tasks
// were spawned) that nobody observed; the others are reported. With `all`, they all are.
function* $scope_join(tasks, all) {
    for (const t of tasks) yield* $task_done(t, false);
    let first = null;
    for (const t of tasks) {
        if (!t.panic) continue;
        const p = $take_panic(t);
        if (p.cancelled) continue; // a cancelled task is not a panic nobody saw
        if (!first && !all) first = p;
        else $report(p);
    }
    // Its tasks are done: the scope's token is no longer the parent of new ones.
    if (tasks.tok) {
        if (tasks.tok.timer !== undefined) {
            clearTimeout(tasks.tok.timer);
            tasks.tok.timer = undefined;
            $pending--;
        }
        $cur.cur = tasks.prev;
    }
    return first;
}

// The end of a scope whose body ran to its end: it panics in turn with the first
// panic nobody observed (`p`, from `$scope_join`), once every task is done.
function $scope_rethrow(p, site) {
    if (p) throw $rethrow(p, site, true);
}

// A scope left by an exception: when it is a panic of a task (not of `main`, which
// ends the program at once) the scope's tasks finish first, as natively. They may
// borrow what the scope's code owns.
function* $scope_fail(tasks, e) {
    if (e instanceof $Panic && $cur !== $mainTask) {
        // The scope's own code panicked: its tasks stop (a cancel of this task reaches them anyway).
        if (!e.cancelled && tasks.tok) $fire(tasks.tok, 3);
        yield* $scope_join(tasks, true);
    }
}

function* $sleep(ms) {
    $check();
    if (ms <= 0) {
        // Other tasks run first: one thread runs every task.
        $readyQ.push($cur);
        yield;
        return;
    }
    const t = $cur;
    $pending++;
    const timer = setTimeout(() => {
        $pending--;
        $wake(t, undefined);
    }, Math.min(ms, 2147483647));
    $park(() => {
        clearTimeout(timer);
        $pending--;
    });
    const v = yield;
    if (v === $CANCEL) throw $cancel_panic($why(t));
}

function $now() {
    return Date.now();
}

// ---------------------------------------------------------------------- queues

// A FIFO queue whose `shift` takes constant time.
class $Queue {
    constructor() {
        this.a = [];
        this.h = 0;
    }
    get length() {
        return this.a.length - this.h;
    }
    push(x) {
        this.a.push(x);
    }
    shift() {
        if (this.h >= this.a.length) return undefined;
        const x = this.a[this.h];
        this.a[this.h++] = undefined;
        if (this.h > 64 && this.h * 2 > this.a.length) {
            this.a = this.a.slice(this.h);
            this.h = 0;
        }
        return x;
    }
    remove(x) {
        const i = this.a.indexOf(x, this.h);
        if (i >= 0) this.a.splice(i, 1);
    }
}

// -------------------------------------------------------------------- channels
// A waiting task is an entry `{t, sel, i, v}` in a queue of its channel:
// `sel` is its `select` (with the case index `i`), `v` the value it sends.

const $CLOSED = { closed: true };
const $NOTREADY = { notready: true };

class $Chan {
    constructor(cap) {
        this.cap = cap;
        this.buf = new $Queue();
        this.closed = false;
        this.recvq = new $Queue();
        this.sendq = new $Queue();
    }
}

function $chan(cap, site) {
    if (cap < 0) $panic("channel capacity is negative", site);
    return new $Chan(cap);
}

function $sel_fire(sel) {
    sel.done = true;
    if (sel.timer !== undefined) {
        clearTimeout(sel.timer);
        sel.timer = undefined;
        $pending--;
    }
}

// The next waiting entry of a queue that has not gone elsewhere.
function $take(q) {
    while (q.length > 0) {
        const e = q.shift();
        if (!e.sel || !e.sel.done) return e;
    }
    return null;
}

function $deliver(e, v) {
    if (e.sel) {
        $sel_fire(e.sel);
        $wake(e.t, { i: e.i, v });
    } else {
        $wake(e.t, v);
    }
}

function $try_send(ch, v) {
    const r = $take(ch.recvq);
    if (r) {
        $deliver(r, v);
        return true;
    }
    if (ch.buf.length < ch.cap) {
        ch.buf.push(v);
        return true;
    }
    return false;
}

function $try_recv(ch) {
    if (ch.buf.length > 0) {
        const v = ch.buf.shift();
        const s = $take(ch.sendq);
        if (s) {
            ch.buf.push(s.v);
            $deliver(s, undefined);
        }
        return v;
    }
    const s = $take(ch.sendq);
    if (s) {
        $deliver(s, undefined);
        return s.v;
    }
    return ch.closed ? $CLOSED : $NOTREADY;
}

function* $send(ch, v, site) {
    $check();
    if (ch.closed) $panic("send on a closed channel", site);
    if ($try_send(ch, v)) return;
    const me = $cur;
    const entry = { t: me, sel: null, i: 0, v };
    ch.sendq.push(entry);
    $park(() => ch.sendq.remove(entry));
    const r = yield;
    if (r === $CANCEL) throw $cancel_panic($why(me));
    if (r === $CLOSED) $panic("send on a closed channel", site);
}

// The value, or $CLOSED once the channel is closed and empty.
function* $recv(ch) {
    $check();
    const r = $try_recv(ch);
    if (r !== $NOTREADY) return r;
    const me = $cur;
    const entry = { t: me, sel: null, i: 0, v: undefined };
    ch.recvq.push(entry);
    $park(() => ch.recvq.remove(entry));
    const v = yield;
    if (v === $CANCEL) throw $cancel_panic($why(me));
    return v;
}

function $close(ch, site) {
    if (ch.closed) $panic("close of a closed channel", site);
    ch.closed = true;
    let e;
    while ((e = $take(ch.recvq))) $deliver(e, $CLOSED);
    while ((e = $take(ch.sendq))) $deliver(e, $CLOSED);
}

let $rotate = 0;

// `cases` are `{send, ch, v}`; `timeout` is -1 without `after`. Returns
// `{i, v}`: the case taken (`cases.length` for the timeout) and the value
// received (or $CLOSED).
function* $select(cases, timeout, site) {
    $check();
    const n = cases.length;
    const start = n > 0 ? $rotate++ % n : 0;
    for (let k = 0; k < n; k++) {
        const i = (start + k) % n;
        const c = cases[i];
        if (c.send) {
            if (c.ch.closed) $panic("send on a closed channel", site);
            if ($try_send(c.ch, c.v)) return { i, v: undefined };
        } else {
            const r = $try_recv(c.ch);
            if (r !== $NOTREADY) return { i, v: r };
        }
    }
    if (timeout === 0) return { i: n, v: undefined };
    const sel = { done: false, timer: undefined };
    const t = $cur;
    const entries = [];
    for (let i = 0; i < n; i++) {
        const c = cases[i];
        const e = { t, sel, i, v: c.v };
        entries.push(e);
        (c.send ? c.ch.sendq : c.ch.recvq).push(e);
    }
    if (timeout > 0) {
        $pending++;
        sel.timer = setTimeout(() => {
            sel.timer = undefined;
            $pending--;
            if (!sel.done) {
                sel.done = true;
                $wake(t, { i: n, v: undefined });
            }
        }, Math.min(timeout, 2147483647));
    }
    $park(() => {
        // Cancelled while it waits: every case leaves its channel's queue, and the timer stops.
        sel.done = true;
        if (sel.timer !== undefined) {
            clearTimeout(sel.timer);
            sel.timer = undefined;
            $pending--;
        }
        for (let i = 0; i < n; i++) (cases[i].send ? cases[i].ch.sendq : cases[i].ch.recvq).remove(entries[i]);
    });
    const r = yield;
    if (r === $CANCEL) throw $cancel_panic($why(t));
    // The cases not taken leave their channels' queues.
    for (let i = 0; i < n; i++) {
        if (i !== r.i) (cases[i].send ? cases[i].ch.sendq : cases[i].ch.recvq).remove(entries[i]);
    }
    if (r.i < n && cases[r.i].send && r.v === $CLOSED) $panic("send on a closed channel", site);
    return r;
}

// ------------------------------------------------------- mutexes and atomics

class $Mutex {
    constructor(v) {
        this.v = v;
        this.locked = false;
        this.owner = null;
        this.q = new $Queue();
        // A task panicked while it held the lock: the value may be half changed.
        this.poisoned = false;
    }
}

const $POISONED = "the Mutex is poisoned: a task panicked while holding it";

function* $lock(m, site) {
    $check();
    if (!m.locked) {
        m.locked = true;
        m.owner = $cur;
    } else {
        if (m.owner === $cur) $panic("the Mutex is already locked by this task", site);
        const me = $cur;
        m.q.push(me);
        $park(() => m.q.remove(me));
        // The lock is handed over: this task owns it when it runs again.
        if ((yield) === $CANCEL) throw $cancel_panic($why(me));
    }
    if (m.poisoned) {
        $unlock(m);
        $panic($POISONED, site);
    }
}

// `with` was left by an exception `e`: a panic poisons the Mutex; either way it is unlocked.
function $poison(m, e) {
    $mask(-1);
    if (e instanceof $Panic) m.poisoned = true;
    $unlock(m);
}

function $unlock(m) {
    const next = m.q.shift();
    if (next) {
        m.owner = next;
        $wake(next, undefined);
    } else {
        m.locked = false;
        m.owner = null;
    }
}

function $atomic_add(a, n, site) {
    a.v = $add(a.v, n, site);
    return a.v;
}

// --------------------------------------------------------------------- budgets
// As in native code (SPEC §10, "Budgets"): a task has a stack of frames, one per
// `scope(...)`, and starts with its spawner's. A budget does not interrupt anything:
// the points that check it fail once it has run out. Tasks do not run in parallel
// here, so nothing needs a lock.

class $Budget {
    constructor(tokens, micro, ms) {
        this.v = 0;
        this.lim_tokens = tokens;
        this.lim_micro = micro;
        this.lim_ms = ms;
        this.used_tokens = 0;
        this.used_micro = 0;
        this.res_tokens = 0;
        this.res_micro = 0;
        this.exceeded = 0; // the first limit it ran out of: 1 tokens, 2 money, 3 time
        this.active = 0;
        this.since = 0;
        this.acc = 0;
    }
}

function $budget_new(tokens, micro, ms) {
    return new $Budget(tokens, micro, ms);
}

function $budget_add(a, n) {
    const sum = a + n;
    return sum > $MAX ? $MAX : sum;
}

function $budget_elapsed(b, now) {
    return b.acc + (b.active > 0 && now > b.since ? now - b.since : 0);
}

function $budget_state(b, now) {
    if (b.exceeded === 0 && b.lim_ms > 0 && $budget_elapsed(b, now) >= b.lim_ms) b.exceeded = 3;
    return b.exceeded;
}

// Each distinct budget of the task's stack, innermost first.
function $budgets() {
    const out = [];
    for (let f = $cur ? $cur.budget : null; f; f = f.parent) {
        if (!out.includes(f.b)) out.push(f.b);
    }
    return out;
}

function $budget_push(b) {
    const now = Date.now();
    if (b.active++ === 0) b.since = now;
    $cur.budget = { b, parent: $cur.budget };
}

// `scope(Limits{ time: d })` only (`budget__enter`, after the push): the tasks of the scope
// that opens are cancelled when the time of its budget is up (SPEC §9, "Cancellation").
// Other pushes (an agent's `limits`) do not touch the token of the scope they run in.
function $budget_deadline() {
    const f = $cur.budget;
    if (!f) return;
    const b = f.b;
    const now = Date.now();
    const left = b.lim_ms > 0 ? Math.max(0, b.lim_ms - $budget_elapsed(b, now)) : -1;
    const sc = $cur.cur;
    if (left >= 0 && sc && sc !== $cur.tok && !sc.deadline) {
        sc.deadline = now + left;
        $pending++;
        sc.timer = setTimeout(() => {
            sc.timer = undefined;
            $pending--;
            $fire(sc, 4);
        }, Math.min(left, 2147483647));
    }
}

function $budget_pop() {
    const f = $cur.budget;
    if (!f) return;
    const now = Date.now();
    if (--f.b.active === 0 && now > f.b.since) f.b.acc += now - f.b.since;
    $budget_state(f.b, now);
    $cur.budget = f.parent;
}

function $budget_message(code, b, now) {
    if (code === 1) return `the budget ran out of tokens: used ${b.used_tokens} of ${b.lim_tokens}`;
    if (code === 2) return `the budget ran out of money: used ${b.used_micro} of ${b.lim_micro} micro-USD`;
    if (code === 3) return `the budget ran out of time: ${$duration_str(b.lim_ms)}`;
    return "";
}

// "" when no budget of the task has run out, else why.
function $budget_failed(now) {
    for (const b of $budgets()) {
        const code = $budget_state(b, now);
        if (code !== 0) return $budget_message(code, b, now);
    }
    return "";
}

function $budget_check() {
    return $budget_failed(Date.now());
}

function $budget_use(b, tokens, micro) {
    if (tokens > 0) {
        b.used_tokens = $budget_add(b.used_tokens, tokens);
        if (b.lim_tokens > 0 && b.used_tokens > b.lim_tokens && b.exceeded === 0) b.exceeded = 1;
    }
    if (micro > 0) {
        b.used_micro = $budget_add(b.used_micro, micro);
        if (b.lim_micro > 0 && b.used_micro > b.lim_micro && b.exceeded === 0) b.exceeded = 2;
    }
}

function $budget_charge(tokens, micro) {
    for (const b of $budgets()) $budget_use(b, tokens, micro);
    return $budget_failed(Date.now());
}

// Time that went by before (the turns of a durable run that is replayed) is added to every budget.
// With `own`, only the budget of the innermost scope (the ask's own) gets it.
function $budget_time(ms, own) {
    const all = $budgets();
    if (ms > 0 && own && all.length > 0) {
        all[0].acc = $budget_add(all[0].acc, ms);
    } else if (ms > 0) {
        for (const b of all) b.acc = $budget_add(b.acc, ms);
    }
    return $budget_failed(Date.now());
}

// Holds back up to `most` tokens of the answer of a model call on every budget (-1: no budget
// limits tokens, 0: nothing left to hold). While others hold tokens, a call takes half of what is left.
function $budget_reserve_up_to(most) {
    const all = $budgets();
    let least = -1;
    let contended = false;
    let heldByOthers = false;
    for (const b of all) {
        if (b.lim_tokens <= 0) continue;
        const gone = b.used_tokens + b.res_tokens;
        const left = gone >= b.lim_tokens ? 0 : b.lim_tokens - gone;
        if (least < 0 || left < least) least = left;
        if (b.res_tokens > 0) contended = true;
        if (left === 0 && b.used_tokens < b.lim_tokens) heldByOthers = true;
    }
    if (least < 0) return -1;
    if (least === 0 && heldByOthers) return -2;
    let hold = least;
    if (contended && hold > 1) hold = Math.floor(hold / 2);
    if (hold > most) hold = most;
    if (hold > 0) {
        for (const b of all) b.res_tokens = $budget_add(b.res_tokens, hold);
    }
    return hold;
}

// What is left of a limit (0 tokens, 1 money, 2 time in ms): the least over the stack, or -1.
function $budget_left(kind) {
    const now = Date.now();
    let least = -1;
    for (const b of $budgets()) {
        const limit = kind === 0 ? b.lim_tokens : kind === 1 ? b.lim_micro : b.lim_ms;
        if (limit <= 0) continue;
        const gone = kind === 0 ? b.used_tokens + b.res_tokens : kind === 1 ? b.used_micro + b.res_micro : $budget_elapsed(b, now);
        const left = gone >= limit ? 0 : limit - gone;
        if (least < 0 || left < least) least = left;
    }
    return least;
}

function $budget_reserve(tokens, micro) {
    const all = $budgets();
    for (const b of all) {
        if (b.lim_tokens > 0 && b.used_tokens + b.res_tokens + tokens > b.lim_tokens) return false;
        if (b.lim_micro > 0 && b.used_micro + b.res_micro + micro > b.lim_micro) return false;
    }
    for (const b of all) {
        b.res_tokens = $budget_add(b.res_tokens, tokens);
        b.res_micro = $budget_add(b.res_micro, micro);
    }
    return true;
}

function $budget_settle(heldTokens, heldMicro, tokens, micro) {
    for (const b of $budgets()) {
        b.res_tokens = b.res_tokens > heldTokens ? b.res_tokens - heldTokens : 0;
        b.res_micro = b.res_micro > heldMicro ? b.res_micro - heldMicro : 0;
        $budget_use(b, tokens, micro);
    }
    return $budget_failed(Date.now());
}

function $budget_spent(b, kind) {
    return kind === 0 ? b.used_tokens : kind === 1 ? b.used_micro : $budget_elapsed(b, Date.now());
}

function $budget_exceeded(b) {
    return $budget_state(b, Date.now());
}

// ---------------------------------------------------------------- capabilities
// As in native code: a task has a stack of frames; a closure carries the
// frames it was created under (`link`).

function $caps_push(fn, items) {
    $cur.caps = { fn, items, link: null, parent: $cur.caps };
}

function $caps_pop() {
    if ($cur.caps) $cur.caps = $cur.caps.parent;
}

// A closure that runs within the capabilities of where it was created.
function $closure(f) {
    const link = $cur ? $cur.caps : null;
    if (!link) return f;
    return function* (...args) {
        const t = $cur;
        const saved = t.caps;
        t.caps = { fn: "", items: null, link, parent: saved };
        const r = yield* f(...args);
        t.caps = saved;
        return r;
    };
}

function $url_host(url) {
    // Parsers disagree on these: such a URL matches no host.
    if (/[\\\x00-\x20\x7f]/.test(url)) return "";
    let i = 0;
    for (let k = 0; k + 2 < url.length; k++) {
        if (url[k] === ":" && url[k + 1] === "/" && url[k + 2] === "/") {
            i = k + 3;
            break;
        }
        if (url[k] === "/") break;
    }
    let end = i;
    while (end < url.length && !"/?#".includes(url[end])) end++;
    for (let k = end - 1; k >= i; k--) {
        if (url[k] === "@") {
            i = k + 1;
            break;
        }
    }
    let colon = end;
    if (i < end && url[i] === "[") {
        while (colon > i && url[colon - 1] !== "]") colon--;
    } else {
        const c = url.indexOf(":", i);
        if (c >= 0 && c < end) colon = c;
    }
    return url.substring(i, colon);
}

function $host_matches(pattern, host) {
    const p = pattern.toLowerCase();
    const h = host.toLowerCase();
    if (p === "*") return h.length > 0;
    if (p.startsWith("*.")) {
        const d = p.substring(2);
        return h === d || (h.length > d.length + 1 && h.endsWith("." + d));
    }
    return h === p;
}

function $name_matches(pattern, name) {
    if (pattern.endsWith("*")) return name.startsWith(pattern.substring(0, pattern.length - 1));
    return name === pattern;
}

// The innermost frame that does not allow `kind` on `value`; null if all do.
function $deny_in(top, kind, value) {
    for (let c = top; c; c = c.parent) {
        if (c.link) {
            const d = $deny_in(c.link, kind, value);
            if (d) return d;
            continue;
        }
        let allowed = false;
        for (const item of c.items) {
            const colon = item.indexOf(":");
            const k = colon >= 0 ? item.substring(0, colon) : item;
            const arg = colon >= 0 ? item.substring(colon + 1) : "";
            if (kind === "net") allowed = k === kind && $host_matches(arg, $url_host(value));
            else if (kind === "env") allowed = k === kind && $name_matches(arg, value);
            else if (kind === "exit") allowed = k === kind;
            if (allowed) break;
        }
        if (!allowed) return c;
    }
    return null;
}

function $deny(kind, value) {
    return $cur ? $deny_in($cur.caps, kind, value) : null;
}

function $caps_error(c, what, value, cap) {
    return $error(`\`${c.fn}\` is not allowed to ${what} \`${value}\`: its \`uses\` clause needs ${cap}`);
}

// An absolute URL: a relative one is relative to the page.
function $abs_url(url) {
    if (typeof location !== "undefined" && location.href) {
        try {
            return new URL(url, location.href).href;
        } catch (e) {
            return url;
        }
    }
    return url;
}

// ----------------------------------------------------------------- std/os, io

function $args() {
    return $node ? process.argv.slice(2) : [];
}

function $env(name) {
    if ($deny("env", name)) return null;
    if (!$node) return null;
    const v = process.env[name];
    return v === undefined ? null : v;
}

function $exit(code) {
    const c = $deny("exit", "");
    if (c) throw new $Panic($caps_error(c, "end the program with", "os.exit", "`exit`").message, null);
    throw new $Exit(code);
}

let $stdin = null;

function $read_line() {
    if (!$node) return null;
    if ($stdin === null) $stdin = { buf: new Uint8Array(0), eof: false };
    const fs = require("fs");
    for (;;) {
        const nl = $stdin.buf.indexOf(10);
        if (nl >= 0 || $stdin.eof) {
            if (nl < 0 && $stdin.buf.length === 0) return null;
            const end = nl >= 0 ? nl : $stdin.buf.length;
            let line = $stdin.buf.subarray(0, end);
            $stdin.buf = $stdin.buf.subarray(nl >= 0 ? nl + 1 : end);
            if (line.length > 0 && line[line.length - 1] === 13) line = line.subarray(0, line.length - 1);
            return $dec.decode(line);
        }
        const chunk = Buffer.alloc(65536);
        let n = 0;
        try {
            n = fs.readSync(0, chunk, 0, chunk.length, null);
        } catch (e) {
            if (e.code === "EAGAIN") continue;
            if (e.code === "EOF") n = 0;
            else throw e;
        }
        if (n === 0) {
            $stdin.eof = true;
        } else {
            const joined = new Uint8Array($stdin.buf.length + n);
            joined.set($stdin.buf);
            joined.set(chunk.subarray(0, n), $stdin.buf.length);
            $stdin.buf = joined;
        }
    }
}

function $write(s) {
    $out(s);
}

function $eprint(s) {
    $err_out(s);
}

// --------------------------------------------------------------------- network

// Waits for a promise: the task gets `{v}` or `{error}`.
function* $await(promise) {
    const t = $cur;
    $pending++;
    promise.then(
        (v) => {
            $pending--;
            $wake(t, { v });
        },
        (error) => {
            $pending--;
            $wake(t, { error });
        }
    );
    return yield;
}

function $reason(e) {
    const cause = e && e.cause && e.cause.message;
    return cause || (e && e.message) || String(e);
}

function $headers(lines) {
    const h = new Headers();
    for (const line of lines) {
        if (line.includes("\n") || line.includes("\r")) return { error: "a header cannot contain a line break: " + line };
        const colon = line.indexOf(":");
        if (colon <= 0) continue;
        try {
            h.append(line.substring(0, colon).trim(), line.substring(colon + 1).trim());
        } catch (e) {
            return { error: "a header is not valid: " + line };
        }
    }
    return { h };
}

// The host and port a URL connects to, for messages: "example.org:80".
function $host_port(url) {
    try {
        const u = new URL($abs_url(url));
        return u.hostname + ":" + (u.port || (u.protocol === "https:" || u.protocol === "wss:" ? "443" : "80"));
    } catch (e) {
        return url;
    }
}

function* $http(method, url, lines, body) {
    const denied = $deny("net", $abs_url(url));
    if (denied) return $fail($caps_error(denied, "connect to", url, '`net("<host>")`'));
    const headers = $headers(lines);
    if (headers.error) return $fail($error(headers.error));
    // A budget that has run out stops the request before it starts, and the time
    // it has left is the request's timeout (SPEC §10, "Budgets").
    const spent = $budget_check();
    if (spent) return $fail($error(spent));
    // As in native code: redirects are not followed (a capability allows
    // the first host only), and a body is form data unless it says otherwise.
    const init = { method, headers: headers.h, redirect: "manual" };
    const left = $budget_left(2);
    if (left >= 0) init.signal = AbortSignal.timeout(Math.max(left, 1));
    if (body !== null) {
        init.body = body;
        if (!headers.h.has("content-type")) headers.h.set("content-type", "application/x-www-form-urlencoded");
    }
    const r = yield* $await(
        fetch($abs_url(url), init).then(async (res) => ({ status: res.status, redirect: res.type === "opaqueredirect", text: await res.text() }))
    );
    if (r.error) return $fail($error($budget_check() || "request failed: " + $reason(r.error)));
    const { status, text } = r.v;
    if (r.v.redirect) return $fail($error(`HTTP redirect from ${url}`));
    if (status < 200 || status > 299) return $fail($error(`HTTP ${status} from ${url}: ${text}`));
    return $ok(text);
}

// The events of a server-sent event stream, as `http.sse` sent them: a
// named event comes as `http.event` makes it.
function* $events(url) {
    if (!/^https?:\/\//.test($abs_url(url))) return $fail($error(`only http:// and https:// addresses are supported: \`${url}\``));
    const denied = $deny("net", $abs_url(url));
    if (denied) return $fail($caps_error(denied, "connect to", $host_port(url), '`net("<host>")`'));
    const spent = $budget_check();
    if (spent) return $fail($error(spent));
    const init = { headers: { accept: "text/event-stream" }, redirect: "manual" };
    const left = $budget_left(2);
    if (left >= 0) init.signal = AbortSignal.timeout(Math.max(left, 1));
    const r = yield* $await(fetch($abs_url(url), init));
    if (r.error) return $fail($error($budget_check() || "request failed: " + $reason(r.error)));
    const res = r.v;
    if (res.type === "opaqueredirect") return $fail($error(`HTTP redirect from ${url}`));
    if (res.status < 200 || res.status > 299) return $fail($error(`HTTP ${res.status} from ${url}`));
    const ch = new $Chan(16);
    const reader = res.body.getReader();
    $spawn(function* () {
        const dec = new TextDecoder();
        let text = "";
        let name = "";
        let data = null;
        for (;;) {
            const chunk = yield* $await(reader.read());
            const done = chunk.error || chunk.v.done;
            text += done ? dec.decode() : dec.decode(chunk.v.value, { stream: true });
            for (;;) {
                const m = /\r\n|\r|\n/.exec(text);
                // A `\r` at the end may be the start of `\r\n`.
                if (!m || (m[0] === "\r" && m.index === text.length - 1 && !done)) break;
                const line = text.substring(0, m.index);
                text = text.substring(m.index + m[0].length);
                if (line === "") {
                    if (data !== null) yield* $send(ch, name === "" ? data : "\u0001" + name + "\n" + data, null);
                    name = "";
                    data = null;
                    continue;
                }
                if (line.startsWith(":")) continue;
                const colon = line.indexOf(":");
                const field = colon >= 0 ? line.substring(0, colon) : line;
                let value = colon >= 0 ? line.substring(colon + 1) : "";
                if (value.startsWith(" ")) value = value.substring(1);
                if (field === "data") data = data === null ? value : data + "\n" + value;
                else if (field === "event") name = value;
            }
            if (done) break;
        }
        $close(ch, null);
    }, null);
    return $ok(ch);
}

// WebSocket clients, by number: the `socket` of a Lu `WebSocket`.
const $sockets = new Map();
let $next_socket = 1;

function* $ws_connect(url) {
    if (!url.startsWith("ws://") && !url.startsWith("wss://")) {
        return $fail($error(`only ws:// and wss:// addresses are supported: \`${url}\``));
    }
    const denied = $deny("net", url);
    if (denied) return $fail($caps_error(denied, "connect to", $host_port(url), '`net("<host>")`'));
    let ws;
    try {
        ws = new WebSocket(url);
    } catch (e) {
        return $fail($error(`cannot connect to \`${url}\`: ${$reason(e)}`));
    }
    const s = { ws, inbox: [], waiters: [], closed: false };
    const r = yield* $await(
        new Promise((resolve, reject) => {
            ws.onopen = () => resolve(true);
            ws.onerror = () => reject(new Error("the connection failed"));
            ws.onclose = () => reject(new Error("the server closed the connection"));
        })
    );
    if (r.error) return $fail($error(`cannot connect to \`${url}\`: ${$reason(r.error)}`));
    const deliver = (v) => {
        if (v === null) {
            // Closed: every waiting receiver gets `none`.
            for (const w of s.waiters.splice(0)) {
                $pending--;
                $wake(w, null);
            }
        } else if (s.waiters.length > 0) {
            $pending--;
            $wake(s.waiters.shift(), v);
        } else {
            s.inbox.push(v);
        }
    };
    ws.onmessage = (e) => {
        if (typeof e.data === "string") {
            deliver(e.data);
        } else {
            ws.close(1003);
        }
    };
    ws.onerror = () => {};
    ws.onclose = () => {
        s.closed = true;
        deliver(null);
    };
    const id = $next_socket++;
    $sockets.set(id, s);
    return $ok({ socket: id, client: true, open: new $Mutex(true) });
}

function $ws_send(id, text) {
    const s = $sockets.get(id);
    if (!s || s.closed || s.ws.readyState !== 1) return $fail($error("the WebSocket is closed"));
    s.ws.send(text);
    return $OK;
}

function* $ws_recv(id) {
    const s = $sockets.get(id);
    if (!s) return $ok(null);
    if (s.inbox.length > 0) return $ok(s.inbox.shift());
    if (s.closed) return $ok(null);
    s.waiters.push($cur);
    $pending++;
    return $ok(yield);
}

function $sock_close(id) {
    const s = $sockets.get(id);
    if (!s) return;
    $sockets.delete(id);
    if (!s.closed) s.ws.close(1000);
    s.closed = true;
    for (const w of s.waiters.splice(0)) {
        $pending--;
        $wake(w, null);
    }
}

// ------------------------------------------------------------------------ json
// The same parser as native code, on the UTF-8 bytes, with the same messages.

function $jenc_s(s) {
    let out = '"';
    for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        if (c === 34) out += '\\"';
        else if (c === 92) out += "\\\\";
        else if (c === 10) out += "\\n";
        else if (c === 13) out += "\\r";
        else if (c === 9) out += "\\t";
        else if (c < 0x20) out += "\\u" + c.toString(16).padStart(4, "0");
        else out += s[i];
    }
    return out + '"';
}

class $JP {
    constructor(text) {
        this.s = $enc.encode(text);
        this.text = text;
        this.pos = 0;
        this.err = "";
        this.failed = false;
    }
    ws() {
        const s = this.s;
        while (this.pos < s.length && (s[this.pos] === 32 || s[this.pos] === 10 || s[this.pos] === 13 || s[this.pos] === 9)) this.pos++;
    }
    fail(msg) {
        if (!this.failed) {
            this.failed = true;
            this.err = `${msg} at offset ${this.pos}`;
        }
        return false;
    }
    wrap(what, name) {
        this.err = `in ${what}${name ? ` \`${name}\`` : ""}: ${this.err}`;
        return false;
    }
    peek(c) {
        this.ws();
        return this.pos < this.s.length && this.s[this.pos] === c.charCodeAt(0);
    }
    eat(c) {
        if (!this.peek(c)) return false;
        this.pos++;
        return true;
    }
    expect(c, msg) {
        return this.eat(c) || this.fail(msg);
    }
    word(w) {
        this.ws();
        if (this.pos + w.length > this.s.length) return false;
        for (let i = 0; i < w.length; i++) {
            if (this.s[this.pos + i] !== w.charCodeAt(i)) return false;
        }
        this.pos += w.length;
        return true;
    }
    end() {
        this.ws();
        return this.pos === this.s.length || this.fail("unexpected text after the JSON value");
    }
    null() {
        return this.word("null");
    }
    hex4() {
        if (this.pos + 4 > this.s.length) return this.fail("bad \\u escape") || -1;
        let v = 0;
        for (let i = 0; i < 4; i++) {
            const c = this.s[this.pos++];
            v <<= 4;
            if (c >= 48 && c <= 57) v |= c - 48;
            else if (c >= 97 && c <= 102) v |= c - 87;
            else if (c >= 65 && c <= 70) v |= c - 55;
            else return this.fail("bad \\u escape") || -1;
        }
        return v;
    }
    // A string, or undefined (with the error set).
    str() {
        if (!this.eat('"')) return this.fail("expected a string") || undefined;
        const s = this.s;
        const out = [];
        let start = this.pos;
        const flush = (end) => {
            if (end > start) out.push($dec.decode(s.subarray(start, end)));
        };
        for (;;) {
            if (this.pos >= s.length) return this.fail("unterminated string") || undefined;
            const c = s[this.pos++];
            if (c === 34) {
                flush(this.pos - 1);
                break;
            }
            if (c < 0x20) return this.fail("control character in a string") || undefined;
            if (c !== 92) continue;
            flush(this.pos - 1);
            if (this.pos >= s.length) return this.fail("unterminated string") || undefined;
            const e = s[this.pos++];
            if (e === 34 || e === 92 || e === 47) out.push(String.fromCharCode(e));
            else if (e === 110) out.push("\n");
            else if (e === 116) out.push("\t");
            else if (e === 114) out.push("\r");
            else if (e === 98) out.push("\b");
            else if (e === 102) out.push("\f");
            else if (e === 117) {
                let cp = this.hex4();
                if (cp < 0) return undefined;
                if (cp >= 0xdc00 && cp < 0xe000) return this.fail("unpaired surrogate in a string") || undefined;
                if (cp >= 0xd800 && cp < 0xdc00) {
                    if (this.pos + 2 > s.length || s[this.pos] !== 92 || s[this.pos + 1] !== 117) {
                        return this.fail("unpaired surrogate in a string") || undefined;
                    }
                    this.pos += 2;
                    const low = this.hex4();
                    if (low < 0) return undefined;
                    if (low < 0xdc00 || low >= 0xe000) return this.fail("unpaired surrogate in a string") || undefined;
                    cp = 0x10000 + ((cp - 0xd800) << 10) + (low - 0xdc00);
                }
                out.push(String.fromCodePoint(cp));
            } else {
                return this.fail("bad escape in string") || undefined;
            }
            start = this.pos;
        }
        return out.join("");
    }
    // An integer, or undefined.
    int(unsigned) {
        this.ws();
        const s = this.s;
        const start = this.pos;
        if (this.pos < s.length && s[this.pos] === 45) this.pos++;
        if (this.pos >= s.length || s[this.pos] < 48 || s[this.pos] > 57) {
            this.pos = start;
            return this.fail("expected an integer") || undefined;
        }
        let digits = "";
        while (this.pos < s.length && s[this.pos] >= 48 && s[this.pos] <= 57) digits += String.fromCharCode(s[this.pos++]);
        if (this.pos < s.length && (s[this.pos] === 46 || s[this.pos] === 101 || s[this.pos] === 69)) {
            const save = this.pos;
            if (s[this.pos] === 46) {
                this.pos++;
                while (this.pos < s.length && s[this.pos] === 48) this.pos++;
                if (this.pos < s.length && s[this.pos] >= 49 && s[this.pos] <= 57) {
                    this.pos = save;
                    return this.fail("expected an integer, found a fraction") || undefined;
                }
            }
            if (this.pos < s.length && (s[this.pos] === 101 || s[this.pos] === 69)) {
                this.pos = save;
                return this.fail("expected an integer, found an exponent") || undefined;
            }
        }
        const v = Number((s[start] === 45 ? "-" : "") + digits);
        if (!Number.isSafeInteger(v)) {
            if (unsigned) this.pos = start;
            return this.fail("integer too large") || undefined;
        }
        return v === 0 ? 0 : v;
    }
    // A sized integer; `name` is the type, for the message.
    intRange(min, max, name) {
        this.ws();
        const unsigned = min === 0;
        if (unsigned && !(this.s[this.pos] >= 48 && this.s[this.pos] <= 57)) {
            return this.fail("expected an unsigned integer") || undefined;
        }
        const v = this.int(unsigned);
        if (v === undefined) return undefined;
        // A `u64` has no range of its own to report: past 2^53 is too large.
        if (v < min || v > max) return this.fail("integer out of range for " + name) || undefined;
        return v;
    }
    float(f32) {
        this.ws();
        const start = this.pos;
        if (!this.number()) return undefined;
        const text = $dec.decode(this.s.subarray(start, this.pos));
        const v = Number(text);
        return f32 ? Math.fround(v) : v;
    }
    bool() {
        if (this.word("true")) return true;
        if (this.word("false")) return false;
        return this.fail("expected `true` or `false`") || undefined;
    }
    number() {
        const s = this.s;
        let i = this.pos;
        const digit = (k) => k < s.length && s[k] >= 48 && s[k] <= 57;
        if (i < s.length && s[i] === 45) i++;
        if (i < s.length && s[i] === 48) i++;
        else if (digit(i)) while (digit(i)) i++;
        else return this.fail("invalid number");
        if (i < s.length && s[i] === 46) {
            i++;
            if (!digit(i)) return this.fail("invalid number");
            while (digit(i)) i++;
        }
        if (i < s.length && (s[i] === 101 || s[i] === 69)) {
            i++;
            if (i < s.length && (s[i] === 43 || s[i] === 45)) i++;
            if (!digit(i)) return this.fail("invalid number");
            while (digit(i)) i++;
        }
        this.pos = i;
        return true;
    }
    skip(depth = 0) {
        this.ws();
        const s = this.s;
        if (this.pos >= s.length) return this.fail("expected a value");
        if (depth > 512) return this.fail("too deeply nested");
        const c = s[this.pos];
        if (c === 34) return this.str() !== undefined;
        if (c === 123 || c === 91) {
            const close = c === 123 ? "}" : "]";
            this.pos++;
            if (this.eat(close)) return true;
            for (;;) {
                if (c === 123) {
                    if (this.str() === undefined || !this.expect(":", "expected `:`")) return false;
                }
                if (!this.skip(depth + 1)) return false;
                if (this.eat(close)) return true;
                if (!this.expect(",", c === 123 ? "expected `,` or `}`" : "expected `,` or `]`")) return false;
            }
        }
        if (this.word("true") || this.word("false") || this.word("null")) return true;
        if (c === 45 || (c >= 48 && c <= 57)) return this.number();
        return this.fail("expected a value");
    }
    // Any value, as its text.
    raw() {
        this.ws();
        const start = this.pos;
        if (!this.skip()) return undefined;
        return $dec.decode(this.s.subarray(start, this.pos));
    }
    error() {
        return $error("invalid JSON: " + this.err);
    }
}

// Checks the text as JSON, then decodes it with `decode(p)` (undefined on failure).
function $jdecode(text, decode) {
    const check = new $JP(text);
    if (!(check.skip() && check.end())) return $fail(check.error());
    const p = new $JP(text);
    const v = decode(p);
    if (v === undefined || !p.end()) return $fail(p.error());
    return $ok(v);
}

function $jparse(text) {
    const p = new $JP(text);
    if (!(p.skip() && p.end())) return $fail(p.error());
    return $ok(text);
}

// The JSON inside a model's answer: without a ```json fence around it.
function $json_unfence(s) {
    s = $trim(s);
    if (s.startsWith("```")) {
        let i = 3;
        while (i < s.length && /[a-zA-Z]/.test(s[i])) i++;
        let end = s.length;
        if (end >= i + 3 && s.endsWith("```")) end -= 3;
        if (i < end) s = $trim(s.substring(i, end));
    }
    return s;
}

// -------------------------------------------------------------------------- ui
// `ui.render`: the DOM is changed to match a `View` (`{tag, text, attrs,
// children, handlers}`), keeping the elements that stay.

function $ui_render(selector, view, site) {
    if (typeof document === "undefined") $panic("ui.render needs a page: there is no `document`", site);
    const root = document.querySelector(selector);
    if (!root) $panic(`ui.render: no element matches \`${selector}\``, site);
    $ui_children(root, [view]);
}

function $ui_children(parent, views) {
    for (let i = 0; i < views.length; i++) {
        const v = views[i];
        const dom = parent.childNodes[i];
        if (!dom) parent.appendChild($ui_create(v));
        else if ($ui_same(dom, v)) $ui_update(dom, v);
        else parent.replaceChild($ui_create(v), dom);
    }
    while (parent.childNodes.length > views.length) parent.removeChild(parent.lastChild);
}

function $ui_same(dom, v) {
    if (v.tag === "") return dom.nodeType === 3;
    return dom.nodeType === 1 && dom.$lu_tag === v.tag;
}

function $ui_create(v) {
    if (v.tag === "") return document.createTextNode(v.text);
    const el = document.createElement(v.tag);
    el.$lu_tag = v.tag;
    el.$lu_attrs = new Map();
    el.$lu_handlers = new Map();
    $ui_update(el, v);
    return el;
}

function $ui_update(dom, v) {
    if (v.tag === "") {
        if (dom.data !== v.text) dom.data = v.text;
        return;
    }
    const old = dom.$lu_attrs;
    for (const name of old.keys()) {
        if (!v.attrs.has(name)) {
            dom.removeAttribute(name);
            if (name === "value") dom.value = "";
            if (name === "checked") dom.checked = false;
        }
    }
    for (const [name, value] of v.attrs) {
        if (old.get(name) !== value) dom.setAttribute(name, value);
    }
    dom.$lu_attrs = new Map(v.attrs);
    const handlers = new Map();
    for (const h of v.handlers) handlers.set(h.event, h.run);
    for (const event of handlers.keys()) {
        if (!dom.$lu_handlers.has(event)) dom.addEventListener(event, (e) => $ui_event(dom, event, e));
    }
    dom.$lu_handlers = handlers;
    if (handlers.size > 0) $live = true;
    $ui_children(dom, v.children);
    // What the user typed or chose is in the properties, set last: a
    // `<select>` needs its options, a range input its `max`.
    if (v.attrs.has("value") && dom.value !== v.attrs.get("value")) dom.value = v.attrs.get("value");
    if (v.attrs.has("checked")) dom.checked = true;
}

function $ui_event(dom, event, e) {
    const run = dom.$lu_handlers.get(event);
    if (!run || $ended) return;
    if (event === "submit") e.preventDefault();
    let value = "";
    if (event === "input" || event === "change") {
        const t = e.target;
        value = t && t.type === "checkbox" ? String(!!t.checked) : t && t.value !== undefined ? String(t.value) : "";
    } else if (event === "keydown" || event === "keyup") {
        value = e.key || "";
    }
    $spawn(function* () {
        yield* run(value);
    }, null);
    $kick();
}

// M44: IEEE-754 f16/bf16 and f32 bit conversions (JS parity for std/mem).
const $_f32_buf = new ArrayBuffer(4);
const $_f32_f = new Float32Array($_f32_buf);
const $_f32_u = new Uint32Array($_f32_buf);

function $f32_to_bits(x) {
    $_f32_f[0] = x;
    return $_f32_u[0];
}

function $f32_from_bits(u) {
    $_f32_u[0] = u >>> 0;
    return $_f32_f[0];
}

function $f16_to_f32(h) {
    h &= 0xffff;
    const sign = ((h & 0x8000) << 16) >>> 0;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let out;
    if (exp === 0) {
        if (mant === 0) {
            out = sign;
        } else {
            exp = 1;
            while ((mant & 0x0400) === 0) {
                mant <<= 1;
                exp--;
            }
            mant &= 0x03ff;
            out = (sign | (((exp + 112) << 23) >>> 0) | (mant << 13)) >>> 0;
        }
    } else if (exp === 31) {
        out = (sign | 0x7f800000 | (mant << 13) | (mant ? 0x00400000 : 0)) >>> 0;
    } else {
        out = (sign | (((exp + 112) << 23) >>> 0) | (mant << 13)) >>> 0;
    }
    return $f32_from_bits(out);
}

function $f32_to_f16(x) {
    const u = $f32_to_bits(x);
    const sign = (u >>> 16) & 0x8000;
    const exp = ((u >>> 23) & 0xff) - 127;
    const mant = u & 0x007fffff;
    if (exp === 128) {
        return mant ? (sign | 0x7e00 | (mant >>> 13)) : (sign | 0x7c00);
    }
    let hexp = exp + 15;
    if (hexp >= 31) return sign | 0x7c00;
    if (hexp <= 0) {
        if (hexp < -10) return sign;
        const full = mant | 0x00800000;
        const shift = 14 - hexp;
        const half = 1 << (shift - 1);
        const rem = full & ((1 << shift) - 1);
        let res = full >>> shift;
        if (rem > half || (rem === half && (res & 1))) res++;
        return sign | res;
    }
    const rb = mant & 0x1fff;
    let hmant = mant >>> 13;
    if (rb > 0x1000 || (rb === 0x1000 && (hmant & 1))) {
        hmant++;
        if (hmant === 0x0400) {
            hmant = 0;
            hexp++;
            if (hexp >= 31) return sign | 0x7c00;
        }
    }
    return sign | (hexp << 10) | hmant;
}

function $bf16_to_f32(b) {
    return $f32_from_bits(((b & 0xffff) << 16) >>> 0);
}

function $f32_to_bf16(x) {
    const u = $f32_to_bits(x);
    if ((u & 0x7fffffff) > 0x7f800000) return ((u >>> 16) | 0x0040) & 0xffff;
    const lsb = (u >>> 16) & 1;
    return (((u + 0x7fff + lsb) >>> 16) & 0xffff);
}

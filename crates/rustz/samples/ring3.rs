// Rustz sample: compiled by `rustz` (not rustc) and spawned in Ring 3 by the
// opt-in `probe-rustz` init. It exercises the documented language subset and
// checks its own results, exiting 42 only when every check passed.

struct Point {
    x: i64,
    y: i64,
}

struct Segment {
    start: Point,
    end: Point,
    label: str,
}

struct Quad {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
}

struct Grid {
    cells: [u8; 4],
    count: usize,
}

enum ArrayState {
    Empty,
    Filled([i64; 2]),
}

const BASE_POINT: Point = Point { x: 2, y: 3 };
const COEFFICIENTS: [i64; 4] = [1, 2, 3, 4];
const DEFAULT_SIGNAL: Signal = Signal::Value(7);
const DEFAULT_ARRAY_STATE: ArrayState = ArrayState::Filled([8, 9]);
static SCRATCH_LABEL: str = "scratch";
static mut SCRATCH: Point = Point { x: 0, y: 0 };

enum Signal {
    Stop,
    Value(i64),
    Pair(i64, u8),
}

enum Message {
    Text(str),
    Empty,
}

enum Shape {
    Empty,
    Dot(Point),
}

enum Packet {
    Empty,
    Data(i64, str, u8),
}

enum Inner {
    Value(i64),
    Empty,
}

enum Outer {
    Wrap(Inner),
    Nothing,
}

mod math {
    const OFFSET: i64 = 100;

    fn scale(value: i64) -> i64 {
        return value * 2;
    }

    pub fn adjusted(value: i64) -> i64 {
        return scale(value) + OFFSET;
    }

    pub fn total(values: &[i64]) -> i64 {
        let mut sum = 0;
        for index in 0..values.len() {
            sum = sum + values[index];
        }
        return sum;
    }
}

mod shapes {
    pub struct Box2 {
        pub width: i64,
        pub height: i64,
    }

    fn scale(value: i64) -> i64 {
        return value * 10;
    }

    pub fn area(box2: Box2) -> i64 {
        return scale(box2.width) + box2.height;
    }
}

mod counters {
    pub static mut COUNT: u64 = 0;

    pub fn bump() -> u64 {
        COUNT = COUNT + 1;
        return COUNT;
    }
}

mod outer {
    pub mod inner {
        pub fn value() -> i64 {
            return 9;
        }
    }

    pub fn combined() -> i64 {
        return inner::value() + crate::math::adjusted(1);
    }
}

use shapes::Box2 as Rect;
use math::adjusted as adjust;
mod external;

struct Pair<T, U> {
    pub first: T,
    pub second: U,
}

impl<T, U> Pair<T, U> {
    fn first(self) -> T {
        return self.first;
    }

    fn make(first: T, second: U) -> Self {
        return Self { first, second };
    }

    fn swap(self) -> Pair<U, T> {
        return Pair {
            first: self.second,
            second: self.first,
        };
    }
}

enum Maybe<T> {
    Nothing,
    Just(T),
}

const LIMIT: u8 = 200;
const ALL_BITS: u32 = 0xffff_ffff;
const DOUBLE_LIMIT: u16 = LIMIT as u16 * 2;

static MAGIC: i64 = 0x5a5a;
static BANNER: str = "rustz: subset checks passed\n";
static mut CALLS: u64 = 0;
static mut WIDGET: str = "rustz: static mut str ok\n";

fn bump() {
    CALLS = CALLS + 1;
}

fn sum_to(n: i64) -> i64 {
    let mut total = 0;
    let mut i = 1;
    while i <= n {
        total = total + i;
        i = i + 1;
    }
    return total;
}

fn fib(n: i64) -> i64 {
    if n < 2 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn classify(value: i64) -> i64 {
    if value < 0 {
        return 1;
    } else if value == 0 {
        return 2;
    } else {
        return 3;
    }
}

fn echo(s: str) -> str {
    return s;
}

fn count_evens(n: i64) -> i64 {
    let mut count = 0;
    let mut i = 0;
    while i < n {
        i = i + 1;
        if i % 2 != 0 {
            continue;
        }
        count = count + 1;
    }
    return count;
}

fn checksum(limit: u8) -> u64 {
    let mut total: u64 = 0;
    let mut i: u8 = 0;
    loop {
        if i >= limit {
            break;
        }
        if i % 2 == 0 {
            total = total + i as u64;
        } else {
            total = total + (i as u64) * 2;
        }
        i = i + 1;
    }
    return total;
}

fn describe_signal(signal: Signal) -> i64 {
    return match signal {
        Signal::Stop => 0,
        Signal::Value(value) => value,
        Signal::Pair(first, second) => first + second as i64,
    };
}

fn message_text(message: Message) -> str {
    return match message {
        Message::Text(text) => text,
        Message::Empty => "",
    };
}

fn shape_score(shape: Shape) -> i64 {
    return match shape {
        Shape::Empty => 0,
        Shape::Dot(p) => p.x * p.y,
    };
}

fn first_even(limit: i64) -> Option {
    let mut i = 0;
    while i <= limit {
        if i % 2 == 0 {
            return Option::Some(i);
        }
        i = i + 1;
    }
    return Option::None;
}

fn checked_byte(value: i64) -> Result {
    if value < 0 {
        return Result::Err(-1);
    } else if value > 255 {
        return Result::Err(-2);
    }
    return Result::Ok(value);
}

fn build_packet(flag: bool) -> Packet {
    if flag {
        return Packet::Data(7, "packet", 9);
    }
    return Packet::Empty;
}

fn choose_option(flag: bool) -> Option {
    return match flag {
        true => Option::Some(11),
        false => Option::None,
    };
}

fn make_point(x: i64, y: i64) -> Point {
    return Point { x, y };
}

fn add_points(a: Point, b: Point) -> Point {
    return Point { x: a.x + b.x, y: a.y + b.y };
}

fn scale_point(point: Point, factor: i64) -> Point {
    return Point {
        x: point.x * factor,
        y: point.y * factor,
    };
}

fn make_quad(a: i64, b: i64, c: i64, d: i64) -> Quad {
    return Quad { a, b, c, d };
}

fn sum_quad(quad: Quad) -> i64 {
    return match quad {
        Quad { a, b, c, d } => a + b + c + d,
    };
}

fn sum_array(values: [i64; 4]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < 4 {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}

fn make_array() -> [i64; 4] {
    return [1, 2, 3, 4];
}

fn grid_sum(grid: Grid) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < grid.count {
        total = total + grid.cells[index] as i64;
        index = index + 1;
    }
    return total;
}

fn increment(value: &mut i64) {
    *value = *value + 1;
}

fn sum_slice(values: &[i64]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < values.len() {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}

fn fill_slice(values: &mut [i64], value: i64) {
    let mut index: usize = 0;
    while index < values.len() {
        values[index] = value;
        index = index + 1;
    }
}

fn set_point_x(point: &mut Point, value: i64) {
    (*point).x = value;
}

fn string_length(text: &str) -> usize {
    return text.len();
}

fn first_text(texts: &[str]) -> str {
    return texts[0];
}

fn identity<T>(value: T) -> T {
    return value;
}

fn make_pair<A, B>(first: A, second: B) -> Pair<A, B> {
    return Pair { first, second };
}

fn first_item<T>(values: &[T]) -> T {
    return values[0];
}

fn maybe_value<T>(value: T, enabled: bool) -> Maybe<T> {
    if enabled {
        return Maybe::Just(value);
    }
    return Maybe::Nothing;
}

fn set_value<T>(place: &mut T, value: T) {
    *place = value;
}

fn sum_range(end: usize) -> i64 {
    let mut total = 0;
    for index in 0..end {
        total = total + index as i64;
    }
    return total;
}

trait Score {
    fn score(self) -> i64;
    fn add(&self, delta: i64) -> i64;
    fn bump(&mut self);
    fn from_parts(x: i64, y: i64) -> Self;
    fn doubled(&self) -> i64 {
        return self.add(0) * 2;
    }
}

impl Score for Point {
    fn score(self) -> i64 {
        return self.x + self.y;
    }

    fn add(&self, delta: i64) -> i64 {
        return self.x + self.y + delta;
    }

    fn bump(&mut self) {
        self.x = self.x + 1;
    }

    fn from_parts(x: i64, y: i64) -> Self {
        return Self { x, y };
    }
}

impl Point {
    fn product(self) -> i64 {
        return self.x * self.y;
    }
}

fn total_score<T: Score>(value: T) -> i64 {
    return value.score();
}

fn add_score<T: Score>(value: T, delta: i64) -> i64 {
    return value.add(delta);
}

fn bump_score<T: Score>(value: &mut T) {
    value.bump();
}

fn build_point<T: Score>(x: i64, y: i64) -> T {
    return T::from_parts(x, y);
}

struct Number {
    pub value: i64,
}

impl Number {
    fn from_value(value: i64) -> Self {
        return Self { value };
    }
}

trait Quantity {
    fn quantity(self) -> i64;
}

trait DynamicValue {
    fn value(&self) -> i64;
    fn scaled(&self, factor: i64) -> i64;
}

impl DynamicValue for Point {
    fn value(&self) -> i64 {
        return self.x + self.y;
    }

    fn scaled(&self, factor: i64) -> i64 {
        return (self.x + self.y) * factor;
    }
}

impl DynamicValue for Number {
    fn value(&self) -> i64 {
        return self.value * 10;
    }

    fn scaled(&self, factor: i64) -> i64 {
        return self.value * factor;
    }
}

trait DynamicCounter {
    fn bump(&mut self);
    fn current(&self) -> i64;
}

impl DynamicCounter for Number {
    fn bump(&mut self) {
        self.value = self.value + 1;
    }

    fn current(&self) -> i64 {
        return self.value;
    }
}

fn read_dynamic(value: &dyn DynamicValue) -> i64 {
    return value.value();
}

fn scale_dynamic(value: &dyn DynamicValue, factor: i64) -> i64 {
    return value.scaled(factor);
}

fn bump_dynamic(counter: &mut dyn DynamicCounter) {
    counter.bump();
}

impl Quantity for Number {
    fn quantity(self) -> i64 {
        return self.value;
    }
}

impl<T: Quantity> Quantity for Pair<T, T> {
    fn quantity(self) -> i64 {
        return self.first.quantity() + self.second.quantity();
    }
}

impl<T: Quantity> Pair<T, T> {
    fn combined(self) -> i64 {
        return self.first.quantity() + self.second.quantity();
    }
}

fn total_quantity<T: Quantity>(value: T) -> i64 {
    return value.quantity();
}

fn main() -> i64 {
    print("rustz: hello from ring 3\n");

    // Functions, recursion, loops, branches, and `else if` chains.
    if sum_to(10) != 55 {
        return 101;
    }
    if fib(10) != 55 {
        return 102;
    }
    if classify(-5) != 1 || classify(0) != 2 || classify(9) != 3 {
        return 103;
    }
    if count_evens(10) != 5 {
        return 104;
    }
    if checksum(LIMIT) != 29900 {
        return 105;
    }

    // Typed integers: wrapping at the declared width, unsigned comparisons,
    // division and shifts, and arithmetic right shift.
    let wrapped: u8 = 250 + 10;
    if wrapped != 4 {
        return 106;
    }
    let short: i16 = 32767;
    if short + 1 != -32768 {
        return 122;
    }
    let short_unsigned: u16 = 0;
    if short_unsigned - 1 != 65535 {
        return 123;
    }
    let medium: i32 = 2147483647;
    if medium + 1 != -2147483648 {
        return 124;
    }
    let signed_size: isize = -1;
    if signed_size >= 0 {
        return 125;
    }
    let size: usize = 0;
    if size - 1 != 0xffff_ffff_ffff_ffff {
        return 126;
    }
    if DOUBLE_LIMIT != 400 {
        return 127;
    }
    let small: i8 = -128;
    if small - 1 != 127 {
        return 107;
    }
    let big: u32 = ALL_BITS;
    if big <= 0 {
        return 108;
    }
    if ALL_BITS / 2 != 0x7fff_ffff {
        return 109;
    }
    if ALL_BITS >> 31 != 1 {
        return 110;
    }
    let neg: i8 = -8;
    if neg >> 1 != -4 {
        return 111;
    }

    // Casts and bitwise operations.
    let sign_extended: u64 = small as u64;
    if sign_extended != 0xffff_ffff_ffff_ff80 {
        return 112;
    }
    let truncated: u8 = 0x1ff as u8;
    if truncated != 0xff {
        return 113;
    }
    let one: i64 = true as i64;
    if one != 1 {
        return 114;
    }
    let inverted: u8 = !0;
    if inverted != 0xff {
        return 115;
    }
    let flag = true;
    if !flag {
        return 116;
    }
    let combined: i64 = (0xff & 0x0f) | (1 << 10);
    if combined != 1039 {
        return 117;
    }
    let narrow: u8 = 1;
    if narrow << 8 != 1 {
        return 118;
    }

    // Constants, immutable statics, and mutable statics in the data segment.
    if MAGIC != 23130 {
        return 119;
    }
    bump();
    bump();
    if CALLS != 2 {
        return 120;
    }
    WIDGET = echo("rustz: static mut str ok\n");
    print(WIDGET);

    // Structs: construction, field access, field assignment, copies, nested
    // fields, multi-word struct values, and assignment from old field values.
    let origin = Point { x: 0, y: 0 };
    let mut cursor = Point { x: 3, y: 4 };
    if origin.x != 0 || cursor.y != 4 {
        return 128;
    }
    cursor.x = cursor.x + cursor.y;
    cursor.y = cursor.y * 2;
    if cursor.x != 7 || cursor.y != 8 {
        return 129;
    }
    let copy = cursor;
    if copy.x != 7 || copy.y != 8 {
        return 130;
    }
    let mut segment = Segment {
        start: origin,
        end: cursor,
        label: "rustz: structs ok\n",
    };
    if segment.start.x != 0 || segment.end.x != 7 || segment.end.y != 8 {
        return 131;
    }
    segment.start = Point { x: 1, y: 2 };
    segment.end.y = segment.end.y + 16;
    segment.label = "rustz: structs ok\n";
    if segment.start.x != 1 || segment.end.y != 24 {
        return 132;
    }
    let mut swap = Point { x: 1, y: 2 };
    swap = Point { x: swap.y, y: swap.x };
    if swap.x != 2 || swap.y != 1 {
        return 133;
    }
    print(segment.label);

    // Enums and match, including the prelude's concrete Option/Result enums,
    // enum parameters and returns, payload bindings, literal patterns, and
    // block arms.
    if describe_signal(Signal::Pair(10, 5)) != 15 {
        return 134;
    }
    if describe_signal(Signal::Stop) != 0 {
        return 135;
    }
    if describe_signal(Signal::Value(-3)) != -3 {
        return 136;
    }
    if match first_even(5) {
        Option::Some(value) => value,
        Option::None => -1,
    } != 0
    {
        return 137;
    }
    if match first_even(-1) {
        Option::Some(value) => value,
        Option::None => -1,
    } != -1
    {
        return 138;
    }
    let result = checked_byte(200);
    if match result {
        Result::Ok(value) => value,
        Result::Err(code) => code,
    } != 200
    {
        return 139;
    }
    let rejected = checked_byte(300);
    if match rejected {
        Result::Ok(value) => value,
        Result::Err(code) => code,
    } != -2
    {
        return 140;
    }
    if match 2 {
        1 => 10,
        2 => 20,
        _ => 30,
    } != 20
    {
        return 141;
    }
    if match -1 {
        -1 => 1,
        0 => 2,
        _ => 3,
    } != 1
    {
        return 142;
    }
    if match true {
        true => 1,
        false => 0,
    } != 1
    {
        return 143;
    }
    if shape_score(Shape::Dot(Point { x: 6, y: 7 })) != 42 {
        return 144;
    }
    if match Option::Some(9) {
        Option::Some(_) => 1,
        Option::None => 0,
    } != 1
    {
        return 145;
    }
    let optional: Option = Option::Some(5);
    match optional {
        Option::Some(_) => {
            print("rustz: match ok\n");
        }
        Option::None => {
            print("rustz: wrong arm\n");
        }
    };
    print(message_text(Message::Text("rustz: enum str ok\n")));

    // A five-word enum value passed through a function return, matched with a
    // two-word `_` binding, plus a match whose arms produce enum values.
    let packet = build_packet(true);
    if match packet {
        Packet::Data(number, _, byte) => number + byte as i64,
        Packet::Empty => 0,
    } != 16
    {
        return 146;
    }
    let chosen = choose_option(true);
    if match chosen {
        Option::Some(value) => value,
        Option::None => 0,
    } != 11
    {
        return 147;
    }
    match Option::Some(12) {
        Option::Some(value) => {
            if value != 12 {
                return 148;
            }
        }
        Option::None => {
            return 149;
        }
    };

    // Struct parameters and returns, plus field shorthand in literals.
    let base = make_point(2, 3);
    let sum = add_points(base, Point { x: 4, y: 5 });
    if sum.x != 6 || sum.y != 8 {
        return 150;
    }
    let scaled = scale_point(sum, 2);
    if scaled.x != 12 || scaled.y != 16 {
        return 151;
    }
    if scale_point(Point { x: 1, y: 1 }, 9).x != 9 {
        return 152;
    }
    let quad = make_quad(1, 2, 3, 4);
    if sum_quad(quad) != 10 {
        return 164;
    }
    if let Quad { a, b, c, d } = make_quad(5, 6, 7, 8) {
        if a + b + c + d != 26 {
            return 165;
        }
    } else {
        return 166;
    }
    print("rustz: struct abi ok\n");

    // Struct patterns (including nested struct patterns in enum payloads),
    // nested enum patterns, and literal patterns inside payloads.
    let matched_point = match scaled {
        Point { x, y } => x + y,
    };
    if matched_point != 28 {
        return 153;
    }
    let dot = Shape::Dot(Point { x: 5, y: 6 });
    if match dot {
        Shape::Dot(Point { x, y }) => x * y,
        Shape::Empty => 0,
    } != 30
    {
        return 154;
    }
    let outer = Outer::Wrap(Inner::Value(11));
    let score = match outer {
        Outer::Wrap(Inner::Value(value)) => value,
        Outer::Wrap(Inner::Empty) => 0,
        Outer::Nothing => -1,
    };
    if score != 11 {
        return 155;
    }
    if match Option::Some(5) {
        Option::Some(5) => 1,
        Option::Some(_) => 2,
        Option::None => 3,
    } != 1
    {
        return 156;
    }
    if match Outer::Wrap(Inner::Empty) {
        Outer::Wrap(Inner::Value(_)) => 1,
        Outer::Wrap(Inner::Empty) => 2,
        Outer::Nothing => 3,
    } != 2
    {
        return 157;
    }

    // if let, with nested patterns, else, and else if let chains.
    let maybe = Option::Some(21);
    if let Option::Some(value) = maybe {
        if value != 21 {
            return 158;
        }
    } else {
        return 159;
    }
    let mut if_let_total = 0;
    if let Outer::Wrap(Inner::Value(value)) = Outer::Wrap(Inner::Value(7)) {
        if_let_total = if_let_total + value;
    } else {
        return 160;
    }
    if let Option::Some(value) = Option::None {
        return 161;
    } else if let Option::None = Option::None {
        if_let_total = if_let_total + 1;
    } else {
        return 162;
    }
    if if_let_total != 8 {
        return 163;
    }
    print("rustz: nested patterns and if let ok\n");

    // Fixed-size arrays: literals, repeat literals, indexing reads and writes,
    // nested arrays, arrays of structs, array fields, and array parameters
    // and returns.
    let mut values: [i64; 4] = [1, 2, 3, 4];
    if values[0] != 1 || values[3] != 4 {
        return 167;
    }
    values[1] = values[0] + values[3];
    if values[1] != 5 {
        return 168;
    }
    let zeros: [u8; 4] = [0; 4];
    if zeros[0] != 0 || zeros[3] != 0 {
        return 169;
    }
    if sum_array(values) != 13 {
        return 170;
    }
    let made = make_array();
    if made[2] != 3 {
        return 171;
    }
    let mut grid: [[u8; 2]; 2] = [[1, 2], [3, 4]];
    grid[1][0] = 9;
    if grid[0][1] != 2 || grid[1][0] != 9 {
        return 172;
    }
    let points = [Point { x: 1, y: 2 }, Point { x: 3, y: 4 }];
    if points[1].x != 3 {
        return 173;
    }
    let mut buffer = Grid {
        cells: [5, 6, 7, 8],
        count: 4,
    };
    buffer.cells[2] = 70;
    if grid_sum(buffer) != 89 {
        return 174;
    }
    // Dynamic in-bounds index: the ABI version is 0x0001_000c and
    // 0x0001_000c % 4 == 0.
    let dynamic_index: usize = __syscall6(0, 0, 0, 0, 0, 0, 0) as usize % 4;
    if values[dynamic_index] != 1 {
        return 175;
    }
    if let array_copy = values {
        if array_copy[1] != 5 {
            return 176;
        }
    }
    let labels: [str; 2] = ["rustz: array str ok\n", ""];
    print(labels[0]);
    print("rustz: arrays ok\n");

    // References and slices: shared and mutable references, references to
    // statics, references to array elements and struct fields, slices from
    // arrays, mutable slices, `.len()`, and slices of `str`.
    let mut counter = 41;
    increment(&mut counter);
    if counter != 42 {
        return 177;
    }
    let counter_ref: &i64 = &counter;
    if *counter_ref != 42 {
        return 178;
    }
    let static_ref: &i64 = &MAGIC;
    if *static_ref != 23130 {
        return 179;
    }
    let mut referencable = Point { x: 1, y: 2 };
    set_point_x(&mut referencable, 9);
    if referencable.x != 9 || referencable.y != 2 {
        return 180;
    }
    let mut slice_values = [1, 2, 3, 4];
    if sum_slice(&slice_values) != 10 {
        return 181;
    }
    fill_slice(&mut slice_values, 7);
    if sum_slice(&slice_values) != 28 {
        return 182;
    }
    let slice_view: &[i64] = &slice_values;
    if slice_view.len() != 4 {
        return 183;
    }
    if sum_slice(&[1, 2, 3]) != 6 {
        return 184;
    }
    let texts = ["rustz", "enum"];
    if first_text(&texts).len() != 5 {
        return 185;
    }
    if string_length("slices") != 6 {
        return 186;
    }
    if [10, 20, 30].len() != 3 {
        return 187;
    }
    let element = &mut slice_values[0];
    increment(element);
    if slice_values[0] != 8 {
        return 188;
    }
    print("rustz: refs and slices ok\n");

    // while let (including nested patterns), for loops over ranges (exclusive,
    // inclusive, slices' lengths, continue/break), and integer output.
    let mut countdown = Option::Some(3);
    let mut while_let_total = 0;
    while let Option::Some(value) = countdown {
        while_let_total = while_let_total + value;
        if value == 0 {
            countdown = Option::None;
        } else {
            countdown = Option::Some(value - 1);
        }
    }
    if while_let_total != 6 {
        return 189;
    }
    let mut nested = Outer::Wrap(Inner::Value(2));
    let mut nested_total = 0;
    while let Outer::Wrap(Inner::Value(value)) = nested {
        nested_total = nested_total + value;
        if value == 0 {
            nested = Outer::Nothing;
        } else {
            nested = Outer::Wrap(Inner::Value(value - 1));
        }
    }
    if nested_total != 3 {
        return 190;
    }
    let mut for_total = 0;
    for index in 1..5 {
        for_total = for_total + index;
    }
    if for_total != 10 {
        return 191;
    }
    let mut inclusive_total = 0;
    for index in 0..=4 {
        inclusive_total = inclusive_total + index;
    }
    if inclusive_total != 10 {
        return 192;
    }
    let mut array_for = [0; 4];
    for index in 0..array_for.len() {
        array_for[index] = index as i64 * 2;
    }
    if sum_slice(&array_for) != 12 {
        return 193;
    }
    let mut skipped_total = 0;
    for index in 0..10 {
        if index % 2 == 0 {
            continue;
        }
        if index > 5 {
            break;
        }
        skipped_total = skipped_total + index;
    }
    if skipped_total != 9 {
        return 194;
    }
    if sum_range(4) != 6 {
        return 195;
    }
    print("rustz: number=");
    print_i64(12345);
    print("rustz: negative=");
    print_i64(-42);
    print("rustz: min=");
    print_i64(-9223372036854775808);
    print("rustz: zero=");
    print_i64(0);
    print("rustz: loops and formatting ok\n");

    // Modules: qualified paths, private/public visibility, per-module function
    // labels for identical private names, `use` aliases, module state, and
    // module-qualified types.
    if math::adjusted(3) != 106 {
        return 196;
    }
    if adjust(4) != 108 {
        return 197;
    }
    if math::total(&[1, 2, 3, 4]) != 10 {
        return 198;
    }
    counters::COUNT = 5;
    if counters::COUNT != 5 {
        return 199;
    }
    counters::COUNT = 0;
    if counters::bump() != 1 || counters::COUNT != 1 {
        return 200;
    }
    let rect = Rect { width: 3, height: 4 };
    if shapes::area(rect) != 34 {
        return 201;
    }
    let rect2 = shapes::Box2 { width: 5, height: 6 };
    if shapes::area(rect2) != 56 {
        return 202;
    }
    if outer::combined() != 111 {
        return 203;
    }
    print("rustz: modules ok\n");

    // Generic functions and generic struct/enum types, monomorphized per
    // concrete type argument set (i64, bool, u8, str, Point-like aggregates).
    if identity(7) != 7 || !identity(true) {
        return 204;
    }
    let generic_pair = make_pair(3, true);
    if generic_pair.first != 3 || !generic_pair.second {
        return 205;
    }
    let explicit_pair: Pair<u8, i64> = make_pair(250, -5);
    if explicit_pair.first != 250 || explicit_pair.second != -5 {
        return 206;
    }
    let inferred_pair = Pair {
        first: "rustz",
        second: 4,
    };
    if inferred_pair.second != 4 || inferred_pair.first.len() != 5 {
        return 207;
    }
    let generic_array = [4, 5, 6];
    if first_item(&generic_array) != 4 {
        return 208;
    }
    let generic_words = ["first", "second"];
    if first_item(&generic_words).len() != 5 {
        return 209;
    }
    let just = maybe_value(11, true);
    let nothing: Maybe<i64> = Maybe::Nothing;
    let just_value = match just {
        Maybe::Just(value) => value,
        Maybe::Nothing => 0,
    };
    let nothing_value = match nothing {
        Maybe::Just(value) => value,
        Maybe::Nothing => 0,
    };
    if just_value != 11 || nothing_value != 0 {
        return 210;
    }
    let mut mutable_generic = 1;
    set_value(&mut mutable_generic, 9);
    if mutable_generic != 9 {
        return 211;
    }
    print("rustz: generics ok\n");

    // External module (`mod external;` resolves to
    // crates/rustz/samples/external.rs in the kernel build).
    if external::double(21) != 42 || external::OFFSET != 5 {
        return 212;
    }
    let mut external_counter = external::Counter { value: 7 };
    external_counter.value = external_counter.value + external::bump() as i64;
    if external_counter.value != 8 || external::bump() != 2 || external::CALLS != 2 {
        return 213;
    }
    print("rustz: external module ok\n");

    // Aggregate constants/statics and array patterns.
    if BASE_POINT.x != 2 || BASE_POINT.y != 3 {
        return 214;
    }
    if COEFFICIENTS[2] != 3 {
        return 215;
    }
    let from_signal = match DEFAULT_SIGNAL {
        Signal::Stop => 0,
        Signal::Value(value) => value,
        Signal::Pair(first, _second) => first,
    };
    if from_signal != 7 {
        return 216;
    }
    SCRATCH.x = BASE_POINT.x + COEFFICIENTS[3];
    SCRATCH.y = SCRATCH_LABEL.len() as i64;
    if SCRATCH.x != 6 || SCRATCH.y != 7 {
        return 217;
    }
    let pattern_sum = match COEFFICIENTS {
        [first, 2, third, _fourth] => first + third,
        [_first, _, _, _fourth] => 0,
    };
    if pattern_sum != 4 {
        return 218;
    }
    let nested_pattern = [[1, 2], [3, 4]];
    let nested_sum = match nested_pattern {
        [[a, b], [c, d]] => a + b + c + d,
    };
    if nested_sum != 10 {
        return 219;
    }
    let pattern_point = Point { x: 5, y: 6 };
    let point_match = match pattern_point {
        Point { x: 5, y } => y,
        Point { x, y: _ } => x,
    };
    if point_match != 6 {
        return 220;
    }
    let array_state = match DEFAULT_ARRAY_STATE {
        ArrayState::Filled([a, b]) => a + b,
        ArrayState::Empty => 0,
    };
    if array_state != 17 {
        return 221;
    }
    print("rustz: aggregate consts and array patterns ok\n");

    // Traits, trait bounds, inherent and trait methods, and auto-deref through
    // &Point / &mut Point receivers.
    let mut scored = Point { x: 2, y: 3 };
    if total_score(scored) != 5 {
        return 222;
    }
    if add_score(scored, 10) != 15 {
        return 223;
    }
    if scored.product() != 6 {
        return 224;
    }
    bump_score(&mut scored);
    if scored.x != 3 {
        return 225;
    }
    let scored_ref: &Point = &scored;
    if scored_ref.add(1) != 7 {
        return 226;
    }
    let scored_mut: &mut Point = &mut scored;
    scored_mut.bump();
    if scored.x != 4 {
        return 227;
    }
    print("rustz: traits and methods ok\n");

    // Associated functions, default trait methods, and `Self` types.
    let built: Point = build_point(5, 6);
    if built.score() != 11 || built.doubled() != 22 {
        return 228;
    }
    let from_assoc = Point::from_parts(2, 8);
    if from_assoc.add(1) != 11 {
        return 229;
    }
    print("rustz: Self, defaults, and associated functions ok\n");

    // General formatting intrinsic: display, radix specs, escapes, and
    // width-correct signed radix formatting.
    __format(
        1,
        "rustz: format={} hex={:x} upper={:X} bin={:b} oct={:o} bool={} text={}\n",
        -42,
        255,
        255,
        5,
        8,
        true,
        "ok",
    );
    let narrow_value: i8 = -1;
    let wide_value: i64 = -1;
    __format(
        1,
        "rustz: narrow={:x} wide={:x} braces={{}} ok\n",
        narrow_value,
        wide_value,
    );
    print("rustz: format intrinsic ok\n");

    // Generic impl blocks: inherent methods/associated functions on Pair<T, U>,
    // and a generic trait impl for Pair<T, T> with a trait bound.
    let impl_pair = Pair { first: 3, second: 4 };
    if impl_pair.first() != 3 {
        return 230;
    }
    let swapped_impl = impl_pair.swap();
    if swapped_impl.first != 4 || swapped_impl.second != 3 {
        return 231;
    }
    let constructed: Pair<u8, i64> = Pair::make(250, -5);
    if constructed.first != 250 || constructed.second != -5 {
        return 232;
    }
    let number = Number::from_value(5);
    if number.quantity() != 5 {
        return 233;
    }
    let numbers: Pair<Number, Number> = Pair {
        first: Number::from_value(5),
        second: Number::from_value(6),
    };
    if numbers.combined() != 11 || numbers.quantity() != 11 || total_quantity(numbers) != 11 {
        return 234;
    }
    print("rustz: generic impls ok\n");

    // Trait objects: &dyn / &mut dyn coercions and vtable dispatch.
    let dyn_point = Point { x: 2, y: 3 };
    let dyn_number = Number { value: 4 };
    let dyn_object: &dyn DynamicValue = &dyn_point;
    if read_dynamic(dyn_object) != 5 {
        return 235;
    }
    if read_dynamic(&dyn_number) != 40 {
        return 236;
    }
    if scale_dynamic(&dyn_point, 3) != 15 {
        return 237;
    }
    if scale_dynamic(&dyn_number, 5) != 20 {
        return 238;
    }
    let mut dyn_counter = Number { value: 10 };
    let counter_object: &mut dyn DynamicCounter = &mut dyn_counter;
    bump_dynamic(counter_object);
    counter_object.bump();
    if counter_object.current() != 12 {
        return 239;
    }
    if dyn_counter.value != 12 {
        return 240;
    }
    print("rustz: trait objects ok\n");

    // String parameters and returns, and the prelude's print (syscall write).
    print(BANNER);

    // Raw syscall access: syscall 0 reports the ABI version (> 0).
    if __syscall6(0, 0, 0, 0, 0, 0, 0) <= 0 {
        return 121;
    }

    return 42;
}

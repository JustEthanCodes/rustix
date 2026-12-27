// Compiled by rustz *running on Rustix* (installed and invoked by the opt-in
// `probe-rustz` init). The resulting ELF is written to RWFS, executed on
// Rustix, and must print its marker and exit 42.

struct Point {
    x: i64,
    y: i64,
}

const BASE: Point = Point { x: 2, y: 3 };
const OFFSETS: [i64; 3] = [2, 3, 15];

mod helpers;

use helpers::twice;

trait Scale {
    fn scale(self, factor: i64) -> i64;
    fn origin() -> Self;
    fn scale_twice(self) -> i64 {
        return self.scale(2) + self.scale(1);
    }
}

impl Scale for Point {
    fn scale(self, factor: i64) -> i64 {
        return (self.x + self.y) * factor;
    }

    fn origin() -> Self {
        return Self { x: 0, y: 0 };
    }
}

trait Measured {
    fn measure(&self) -> i64;
}

impl Measured for Point {
    fn measure(&self) -> i64 {
        return self.x + self.y;
    }
}

fn measure_dynamic(value: &dyn Measured) -> i64 {
    return value.measure();
}

struct Holder<T> {
    pub value: T,
}

impl<T> Holder<T> {
    fn get(self) -> T {
        return self.value;
    }
}

trait Amount {
    fn amount(self) -> i64;
}

impl Amount for Point {
    fn amount(self) -> i64 {
        return self.x + self.y;
    }
}

impl<T: Amount> Amount for Holder<T> {
    fn amount(self) -> i64 {
        return self.value.amount();
    }
}

fn total_amount<T: Amount>(value: T) -> i64 {
    return value.amount();
}

fn scaled<T: Scale>(value: T, factor: i64) -> i64 {
    return value.scale(factor);
}

fn identity<T>(value: T) -> T {
    return value;
}

fn maybe_double(value: i64) -> Option {
    if value > 0 {
        return Option::Some(twice(value) + helpers::nested::offset() - 1);
    }
    return Option::None;
}

fn sum(values: &[i64]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < values.len() {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}

fn bump(value: &mut i64) {
    *value = *value + 1;
}

fn main() -> i64 {
    let point = BASE;
    if scaled(point, 2) != 10 {
        return 9;
    }
    if point.scale_twice() != 15 {
        return 10;
    }
    let origin = Point::origin();
    if origin.x != 0 || origin.y != 0 {
        return 11;
    }
    if measure_dynamic(&point) != 5 {
        return 14;
    }
    let holder = Holder { value: point };
    if holder.get().x != 2 {
        return 12;
    }
    let boxed = Holder { value: point };
    if total_amount(boxed) != 5 {
        return 13;
    }
    let values = OFFSETS;
    let pattern_sum = match values {
        [a, b, c] => a + b + c,
    };
    if pattern_sum != 20 {
        return 1;
    }
    if sum(&values) != 20 {
        return 1;
    }
    let mut counter = 19;
    bump(&mut counter);
    if counter != 20 {
        return 6;
    }
    let mut range_total = 0;
    for index in 0..3 {
        range_total = range_total + index;
    }
    if range_total != 3 {
        return 7;
    }
    let mut countdown = Option::Some(2);
    let mut countdown_total = 0;
    while let Option::Some(value) = countdown {
        countdown_total = countdown_total + value;
        if value == 0 {
            countdown = Option::None;
        } else {
            countdown = Option::Some(value - 1);
        }
    }
    if countdown_total != 3 {
        return 8;
    }
    let doubled = maybe_double(identity(values[2]));
    if let Option::Some(value) = doubled {
        if value != 30 {
            return 2;
        }
    } else {
        return 3;
    }
    match doubled {
        Option::Some(value) => {
            if value == 30 {
                print("rustz on rustix: compiled on rustix\n");
                __format(1, "rustz on rustix: format={} hex={:x}\n", 42, 255);
                return 42;
            }
        }
        Option::None => {
            return 4;
        }
    };
    return 5;
}

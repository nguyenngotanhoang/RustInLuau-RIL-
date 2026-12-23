mod common;

use common::check;

#[test]
fn indexed_integer_compound_operators() {
    check(
        "simple",
        r#"
fn pos() -> usize { println!("index"); 0 }
fn val() -> i32 { println!("value"); 3 }
fn frac() -> f64 { println!("float"); 0.75 }
fn main() {
    let mut xs: Vec<i32> = vec![34];
    xs[pos()] /= val();
    xs[pos()] %= 7;
    xs[pos()] ^= 3;
    xs[pos()] &= 6;
    xs[pos()] |= 3;
    xs[pos()] <<= 2;
    xs[pos()] >>= 1;
    xs[frac() as i32] += 1;
    println!("{}", xs[0]);
}
"#,
        "value\nindex\nindex\nindex\nindex\nindex\nindex\nindex\nfloat\n15",
    );
}

#[test]
fn packed_and_buffered_targets() {
    check(
        "packed",
        r#"
#[packed]
struct Pair { a: i32, b: i32 }
fn pos() -> usize { println!("index"); 0 }
fn val() -> i32 { println!("value"); 3 }
fn main() {
    let mut xs: BufferVec<i32> = BufferVec::with_capacity(1);
    xs.push(37);
    xs[pos()] /= val();
    xs[pos()] += 2;
    let mut pairs: BufferVec<Pair> = BufferVec::with_capacity(1);
    pairs.push(Pair { a: 3, b: 1 });
    pairs[pos()] = Pair { a: 9, b: 17 };
    pairs[pos()].b %= val();
    let mut ys: Vec<Pair> = vec![Pair { a: 3, b: 7 }];
    ys[pos()].a ^= 6;
    println!("{} {} {} {} {}", xs[0], pairs[0].a, pairs[0].b, ys[0].a, ys[0].b);
}
"#,
        "value\nindex\nindex\nindex\nvalue\nindex\nindex\n14 9 2 5 7",
    );
}

#[test]
fn nested_receivers_and_tuple_fields() {
    check(
        "nested",
        r#"
struct Item { n: i32 }
fn row() -> usize { println!("row"); 1 }
fn col() -> usize { println!("col"); 0 }
fn main() {
    let mut items = vec![Item {n: 11}, Item {n: 12}];
    items[row()].n %= 5;
    let mut grid: Vec<Vec<i32>> = vec![vec![1], vec![9]];
    grid[row()][col()] /= 3;
    let mut pairs = vec![(20, 7)];
    pairs[col()].0 >>= 2;
    println!("{} {} {}", items[1].n, grid[1][0], pairs[0].0);
}
"#,
        "row\nrow\ncol\ncol\n2 3 5",
    );
}

#[test]
fn stateful_index_uses_the_same_slot_for_read_and_write() {
    check(
        "state",
        r#"
fn tick(state: &mut Vec<i32>) -> i32 {
    let n = state[0];
    state[0] += 1;
    n
}
fn main() {
    let mut state = vec![0];
    let mut a = vec![19, 41];
    a[tick(&mut state)] %= 7;
    let mut map: HashMap<i32, i32> = HashMap::new();
    map.insert(1, 27);
    map[tick(&mut state)] /= 9;
    println!("{} {} {} {}", state[0], a[0], a[1], map[1]);
}
"#,
        "2 5 41 3",
    );
}

#[test]
fn shift_assign_matches_binary_shift() {
    check(
        "shift",
        r#"
fn pos() -> usize { println!("index"); 0 }
fn main() {
    let n: i32 = -8;
    let mut xs: Vec<i32> = vec![n];
    xs[pos()] >>= 2;
    let m: u32 = 2147483648;
    let mut ys: Vec<u32> = vec![m];
    ys[pos()] >>= 2;
    println!("{} {}", xs[0] == (n >> 2), ys[0] == (m >> 2));
}
"#,
        "index\nindex\ntrue true",
    );
}

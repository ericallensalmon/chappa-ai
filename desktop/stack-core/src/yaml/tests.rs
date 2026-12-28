use super::*;
use indexmap::IndexMap;

fn v(text: &str) -> Value {
    from_str(text).unwrap()
}

fn err(r: Result<Value, Error>) -> String {
    r.expect_err("must be refused").to_string()
}

fn nested_flow(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

fn nested_block(depth: usize) -> String {
    let mut s = String::new();
    for i in 0..depth {
        s.push_str(&" ".repeat(i));
        s.push_str("k:\n");
    }
    s
}

/// `levels` anchors, each a list of `width` aliases of the one before.
fn alias_bomb(levels: usize, width: usize) -> String {
    let mut s = String::from("a0: &a0 lol\n");
    for i in 1..=levels {
        let items = vec![format!("*a{}", i - 1); width].join(", ");
        s.push_str(&format!("a{i}: &a{i} [{items}]\n"));
    }
    s
}

#[test]
fn scalars_resolve_by_the_core_schema() {
    let doc = v(
        "a: yes\nb: no\nc: on\nd: true\ne: False\nf: 0755\ng: 1_000\nh: 0X1F\n\
                 i: 0x1F\nj: 12:30\nk: 1.5\nl: ~\nm:\nn: '1'\no: -7\n",
    );
    assert_eq!(doc["a"], "yes");
    assert_eq!(doc["b"], "no");
    assert_eq!(doc["c"], "on");
    assert_eq!(doc["d"], Value::Bool(true));
    assert_eq!(doc["e"], Value::Bool(false));
    assert_eq!(doc["f"], "0755");
    assert_eq!(doc["g"], "1_000");
    assert_eq!(doc["h"], "0X1F");
    assert_eq!(doc["i"], Value::from(31));
    assert_eq!(doc["j"], "12:30");
    assert_eq!(doc["k"], Value::from(1.5));
    assert!(doc["l"].is_null());
    assert!(doc["m"].is_null());
    assert_eq!(doc["n"], "1");
    assert_eq!(doc["o"], Value::from(-7));
}

#[derive(Debug, serde::Deserialize, PartialEq)]
struct Typed {
    s: Option<String>,
    b: Option<bool>,
    n: Option<u32>,
}

#[test]
fn a_typed_field_takes_its_type_from_the_field() {
    let t: Typed = from_str("s: 8080\nn: 0x10\n").unwrap();
    assert_eq!(t.s.as_deref(), Some("8080"));
    assert_eq!(t.n, Some(16));
    let t: Typed = from_str("s: null\n").unwrap();
    assert_eq!(t.s.as_deref(), None);
    let t: Typed = from_str("s: ~\nb: true\n").unwrap();
    assert_eq!(t.s, None);
    assert_eq!(t.b, Some(true));
    // A YAML 1.1 boolean is not a boolean.
    assert!(from_str::<Typed>("b: yes\n").is_err());
    assert!(from_str::<Typed>("b: 'true'\n").is_err());
    assert!(from_str::<Typed>("n: -1\n").is_err());
    assert!(from_str::<Typed>("n: 4294967296\n").is_err());
    assert!(from_str::<Typed>("n: '5'\n").is_err());
}

#[test]
fn keys_keep_their_kind_and_order() {
    let doc = v("z: 1\n1: a\ntrue: b\na: 2\n");
    let m = doc.as_mapping().unwrap();
    let keys: Vec<&Value> = m.keys().collect();
    assert_eq!(
        keys,
        vec![
            &Value::from("z"),
            &Value::from(1),
            &Value::Bool(true),
            &Value::from("a")
        ]
    );
    assert_eq!(m.get(Value::from(1)), Some(&Value::from("a")));
    assert_eq!(m.get("1"), None);
    let back = to_string(&doc).unwrap();
    assert_eq!(v(&back), doc);
}

#[test]
fn a_duplicate_key_is_refused_at_every_level() {
    let e = err(from_str("a: 1\na: 2\n"));
    assert!(e.contains("duplicate"), "{e}");
    let e = err(from_str("x:\n  a: 1\n  a: 2\n"));
    assert!(e.contains("duplicate"), "{e}");
    // Also into a passthrough map the model keeps whole.
    assert!(from_str::<IndexMap<String, Value>>("a: 1\na: 2\n").is_err());
    assert!(from_str::<Typed>("s: a\ns: b\n").is_err());
}

#[test]
fn an_application_tag_is_refused_in_the_apps_own_files() {
    for text in [
        "a: !thing x\n",
        "a: !reset []\n",
        "a: !t {x: 1}\n",
        "!t a: 1\n",
    ] {
        assert!(from_str::<Value>(text).is_err(), "{text}");
    }
    // The core tags still read.
    let doc = v("a: !!str 1\nb: !!int '2'\n");
    assert_eq!(doc["a"], "1");
    assert_eq!(doc["b"], Value::from(2));
}

#[test]
fn a_compose_file_may_carry_tags_and_they_are_ignored() {
    let doc: Value = from_compose_str("services:\n  web:\n    ports: !reset []\n").unwrap();
    assert_eq!(doc["services"]["web"]["ports"], Value::Sequence(vec![]));
    let doc: Value = from_lockfile_str("a: !thing x\n").unwrap();
    assert_eq!(doc["a"], "x");
}

const COMPOSE_MERGE: &str = "\
x-common: &common
  restart: always
  environment:
    A: '1'
x-ports: &ports
  ports:
    - \"80\"
services:
  web:
    <<: *common
    image: nginx
  api:
    <<: [*ports, *common]
    restart: on-failure
";

#[test]
fn a_compose_file_applies_merge_keys_single_and_list() {
    let doc: Value = from_compose_str(COMPOSE_MERGE).unwrap();
    let web = &doc["services"]["web"];
    assert_eq!(web["image"], "nginx");
    assert_eq!(web["restart"], "always");
    assert_eq!(web["environment"]["A"], "1");
    assert!(web.get("<<").is_none());
    let api = &doc["services"]["api"];
    // An entry written in the map wins over a merged one.
    assert_eq!(api["restart"], "on-failure");
    assert_eq!(api["ports"], Value::Sequence(vec!["80".into()]));
    assert_eq!(api["environment"]["A"], "1");
}

#[test]
fn outside_compose_a_merge_key_is_an_ordinary_key() {
    let doc = v("base: &b {x: 1}\nsvc:\n  <<: *b\n  y: 2\n");
    assert_eq!(doc["svc"]["<<"]["x"], Value::from(1));
    assert!(doc["svc"].get("x").is_none());
}

#[test]
fn nesting_deeper_than_the_cap_is_refused() {
    let max = Limits::MAX_DEPTH;
    assert!(from_str::<Value>(&nested_flow(max)).is_ok());
    assert!(from_str::<Value>(&nested_block(max)).is_ok());
    for text in [
        nested_flow(max + 1),
        nested_block(max + 1),
        nested_flow(200_000),
    ] {
        for r in [
            from_str::<Value>(&text),
            from_compose_str::<Value>(&text),
            from_lockfile_str::<Value>(&text),
        ] {
            assert!(r.is_err());
        }
    }
}

#[test]
fn a_document_at_the_depth_cap_reads_on_a_small_stack() {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct Flat {
        name: Option<String>,
        #[serde(flatten)]
        rest: IndexMap<String, Value>,
    }
    let flow = format!("x: {}", nested_flow(Limits::MAX_DEPTH - 1));
    let block = nested_block(Limits::MAX_DEPTH);
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            for text in [&flow, &block] {
                from_str::<Value>(text).unwrap();
                from_compose_str::<Value>(text).unwrap();
                from_lockfile_str::<Value>(text).unwrap();
                from_str::<Flat>(text).unwrap();
                let value: Value = from_str(text).unwrap();
                from_value::<Flat>(value.clone()).unwrap();
                from_str::<Value>(&to_string(&value).unwrap()).unwrap();
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn an_alias_expansion_bomb_is_refused_quickly() {
    // A few lines that would expand to 10^9 nodes.
    let bomb = alias_bomb(9, 10);
    assert!(bomb.len() < 1024);
    for parse in [
        from_str::<Value>,
        from_compose_str::<Value>,
        from_lockfile_str::<Value>,
    ] {
        let t = std::time::Instant::now();
        assert!(parse(&bomb).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }
    // 10^5 expansions are past the cap too; 10^3 are fine.
    assert!(from_str::<Value>(&alias_bomb(5, 10)).is_err());
    assert!(from_str::<Value>(&alias_bomb(3, 10)).is_ok());
}

#[test]
fn a_merge_key_chain_bomb_is_refused() {
    let mut s = String::from("a0: &a0 {k0: v}\n");
    for i in 1..20 {
        s.push_str(&format!(
            "a{i}: &a{i}\n  <<: [*a{p}, *a{p}]\n  k{i}: v\n",
            p = i - 1
        ));
    }
    assert!(from_compose_str::<Value>(&s).is_err());
    assert!(from_str::<Value>(&s).is_err());
}

#[test]
fn too_many_aliases_are_refused() {
    let mut s = String::from("a: &a x\nb: [");
    s.push_str(&vec!["*a"; Limits::MAX_ALIASES + 1].join(", "));
    s.push_str("]\n");
    assert!(from_str::<Value>(&s).is_err());
}

#[test]
fn scalar_text_past_the_cap_is_refused() {
    let big = format!("a: {}\n", "x".repeat(Limits::MAX_SCALAR_BYTES + 1));
    assert!(from_str::<Value>(&big).is_err());
    assert!(from_lockfile_str::<Value>(&big).is_err());
    let fine = format!("a: {}\n", "x".repeat(1 << 20));
    assert!(from_str::<Value>(&fine).is_ok());
}

#[test]
fn a_document_past_the_node_cap_is_refused_and_a_lockfile_gets_more() {
    let n = Limits::MAX_EVENTS + 1;
    let long: String = (0..n).map(|_| "- 1\n").collect();
    assert!(from_str::<Value>(&long).is_err());
    assert!(from_compose_str::<Value>(&long).is_err());
    assert!(from_lockfile_str::<Value>(&long).is_ok());
}

#[test]
fn more_than_one_document_is_refused() {
    assert!(from_str::<Value>("a: 1\n---\nb: 2\n").is_err());
    assert!(from_str::<Value>(&"---\na: 1\n".repeat(1000)).is_err());
}

#[test]
fn from_value_does_not_guess_types_from_text() {
    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct S {
        s: String,
    }
    assert!(from_value::<S>(v("s: 8080\n")).is_err());
    assert!(from_value::<S>(v("s: x\n")).is_ok());
    #[derive(Debug, serde::Deserialize, PartialEq)]
    #[serde(rename_all = "lowercase")]
    enum E {
        One,
        Two,
    }
    assert_eq!(from_value::<E>(Value::from("two")).unwrap(), E::Two);
    assert!(from_value::<E>(v("{one: 1}")).is_err());
    assert!(from_value::<Vec<String>>(Value::Null).unwrap().is_empty());
    // A struct missing a field, and a sequence too long for a tuple.
    assert!(from_value::<S>(v("{}")).is_err());
    assert!(from_value::<(u8,)>(v("[1, 2]")).is_err());
}

#[test]
fn writing_keeps_strings_strings_and_order() {
    let doc = v(
        "z: 'yes'\na: '1'\nb: ''\nc: 'null'\nd: '0755'\ne: \"x: y\"\nf: |\n  one\n  two\n\
         g: a long command line with many words that goes on and on past eighty characters wide\n",
    );
    let text = to_string(&doc).unwrap();
    assert_eq!(v(&text), doc);
    assert!(text.starts_with("z: "), "{text}");
    // A long line is never folded into a block scalar.
    assert!(text.contains("g: a long command line"), "{text}");
}

#[test]
fn numbers_print_like_yaml() {
    assert_eq!(Number::from(6.0).to_string(), "6.0");
    assert_eq!(Number::from(5.4).to_string(), "5.4");
    assert_eq!(Number::from(f64::INFINITY).to_string(), ".inf");
    assert_eq!(Number::from(f64::NAN).to_string(), ".nan");
    assert_eq!(Number::from(-3).to_string(), "-3");
    assert_eq!(Number::from(f64::NAN), Number::from(f64::NAN));
}

#[test]
fn the_debug_text_is_fixed() {
    let doc = v("a: [1, x, true, null, 1.5]\n2: b\n");
    assert_eq!(
        format!("{doc:?}"),
        r#"Mapping {"a": Sequence [Number(1), String("x"), Bool(true), Null, Number(1.5)], 2: String("b")}"#
    );
}

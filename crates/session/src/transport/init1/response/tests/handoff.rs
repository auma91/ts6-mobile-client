use super::*;

const COMMAND: &str = concat!(
    r"initivexpand2 proof=AQ== l=\/wA= omega=+/8= ",
    "beta=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1",
);

fn issued(now: &Rc<Cell<u64>>) -> Response<Time> {
    let mut response = solve(now)
        .into_response(attempt(), endpoint(), &mut Fixture::default())
        .unwrap();
    response.first(attempt(), endpoint()).unwrap();
    response
}

#[test]
fn replay_then_handoff_preserves_client_alpha_and_original_scope() {
    let now = Rc::new(Cell::new(0));
    let mut response = issued(&now);
    now.set(1499);
    response
        .replay(attempt(), endpoint(), &challenge())
        .unwrap()
        .unwrap();
    // An extension called alpha must never replace the locally issued bytes.
    let command = format!(r"{COMMAND} ext_1=a\sb\p\\\/c empty= alpha=AAAA");
    let expansion = response
        .into_expansion(attempt(), endpoint(), command.as_bytes())
        .unwrap();
    drop(command);
    assert_eq!(expansion.deadline_ms(), 1500);
    for (active, source, failure) in other_scopes() {
        assert!(matches!(expansion.inputs(active, source), Err(err) if err == failure));
    }
    let inputs = expansion.inputs(attempt(), endpoint()).unwrap();
    assert_eq!(
        inputs.alpha,
        [0xff, 0xee, 1, 0, 2, 0xff, 0xfe, 0x98, 0xfc, 0x55]
    );
    assert_eq!(inputs.license, [255, 0]);
    assert_eq!(inputs.omega, [251, 255]);
    assert_eq!(inputs.proof, [1]);
    assert_eq!(inputs.beta, std::array::from_fn(|i| i as u8));

    now.set(1500);
    assert!(matches!(
        expansion.inputs(attempt(), endpoint()),
        Err(Failure::Timeout)
    ));
    drop(expansion);
    assert_eq!(Rc::strong_count(&now), 1);
}

#[test]
fn only_an_issued_live_response_accepts_its_own_source() {
    let now = Rc::new(Cell::new(0));
    let command = COMMAND.as_bytes();
    let ready = solve(&now)
        .into_response(attempt(), endpoint(), &mut Fixture::default())
        .unwrap();
    assert!(matches!(
        ready.into_expansion(attempt(), endpoint(), command),
        Err(Failure::InvalidState)
    ));
    for (active, source, failure) in other_scopes() {
        assert!(matches!(
            issued(&now).into_expansion(active, source, command),
            Err(err) if err == failure
        ));
    }
    let live = issued(&now);
    let mut retired = issued(&now);
    now.set(1500);
    assert!(matches!(
        live.into_expansion(attempt(), endpoint(), command),
        Err(Failure::Timeout)
    ));
    assert_eq!(
        retired.replay(attempt(), endpoint(), &challenge()),
        Err(Failure::Timeout)
    );
    assert!(matches!(
        retired.into_expansion(attempt(), endpoint(), command),
        Err(Failure::InvalidState)
    ));
    assert_eq!(Rc::strong_count(&now), 1);
}

#[test]
fn crossing_the_deadline_during_parse_discards_the_result() {
    struct Ticking(Rc<Cell<u64>>);
    impl Clock for Ticking {
        fn now_ms(&self) -> u64 {
            let now = self.0.get();
            self.0.set(now + 1);
            now
        }
    }
    for command in [COMMAND.as_bytes(), b"malformed"] {
        let now = Rc::new(Cell::new(0));
        let mut response = solve_with_clock(Ticking(now.clone()))
            .into_response(attempt(), endpoint(), &mut Fixture::default())
            .unwrap();
        response.first(attempt(), endpoint()).unwrap();
        now.set(1499);
        assert!(matches!(
            response.into_expansion(attempt(), endpoint(), command),
            Err(Failure::Timeout)
        ));
    }
}

fn check(command: &[u8]) -> Result<(), Failure> {
    issued(&Rc::new(Cell::new(0)))
        .into_expansion(attempt(), endpoint(), command)
        .map(drop)
}

#[test]
fn require_a_single_exact_command_with_unique_well_formed_fields() {
    for prefix in [
        "",
        "initivexpand",
        "Initivexpand2",
        " initivexpand2",
        "initivexpand2 ",
    ] {
        let command = COMMAND.replace("initivexpand2", prefix);
        assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));
    }
    for field in COMMAND.split(' ').skip(1) {
        let missing = COMMAND.replace(&format!(" {field}"), "");
        let duplicate = format!("{COMMAND} {field}");
        let (name, _) = field.split_once('=').unwrap();
        let empty = COMMAND.replace(field, &format!("{name}="));
        for command in [missing, duplicate, empty] {
            assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));
        }
    }
    for suffix in [
        " ",
        " x=1 x=2",
        " l=AAAA",
        " flag",
        " =1",
        "  a=b",
        " a-b=1",
        " L=AAAA",
        " x=|a=1",
        " x=a\\",
        r" x=a\q",
        r" x=\n",
        " x=\0",
        " x=\t",
        "\r\n",
        "|initivexpand2",
    ] {
        let command = format!("{COMMAND}{suffix}");
        assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));
    }
    let mut invalid = format!("{COMMAND} x=").into_bytes();
    invalid.push(0xff);
    assert_eq!(check(&invalid), Err(Failure::Protocol));
}

#[test]
fn require_canonical_standard_base64_after_unescaping() {
    let lengths = ["A", "AQ", "AQ=", "AQ==="];
    let padding = ["====", "=QAA", "A=AA", "AQ=A", "AQ==AAAA", "AA==AA=="];
    let unused_bits = ["AAB=", "AR=="];
    let alphabet = ["-_8=", "AAAA\n", "A!AA", "\u{e9}AA"];
    let escapes = [r"\sAAA", r"\\AAA", r"\pAAA", r"\\\/w=="];
    for bad in lengths
        .into_iter()
        .chain(padding)
        .chain(unused_bits)
        .chain(alphabet)
        .chain(escapes)
    {
        let command = COMMAND.replace("AQ==", bad);
        assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));
    }
}

#[test]
fn bound_command_fields_and_decoded_bytes_including_partial_quartets() {
    let mut command = format!("{COMMAND} x=");
    command.push_str(&"x".repeat(16 * 1024 - command.len()));
    assert_eq!(check(command.as_bytes()), Ok(()));
    command.push('x');
    assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));

    let mut command = COMMAND.to_owned();
    for i in 0..28 {
        command.push_str(&format!(" x{i}=1"));
    }
    assert_eq!(check(command.as_bytes()), Ok(()));
    command.push_str(" x28=1");
    assert_eq!(check(command.as_bytes()), Err(Failure::Protocol));

    for (key, limit) in [("l", 4096), ("omega", 512), ("proof", 512), ("beta", 54)] {
        let field = COMMAND.split(' ').find(|f| f.starts_with(key)).unwrap();
        for len in [limit - 1, limit, limit + 1] {
            let mut encoded = Vec::new();
            escaped_base64(&mut encoded, &vec![0xff; len]);
            let value = String::from_utf8(encoded).unwrap();
            let command = COMMAND.replace(field, &format!("{key}={value}"));
            let valid = len == limit || (key != "beta" && len < limit);
            assert_eq!(check(command.as_bytes()).is_ok(), valid);
        }
    }
}

#[test]
fn interior_empty_extension_is_still_subject_to_name_and_duplicate_checks() {
    let now = Rc::new(Cell::new(0));
    let receive = |token: &str| {
        let text = COMMAND.replace(" omega=", &format!(" {token} omega="));
        issued(&now).into_expansion(attempt(), endpoint(), text.as_bytes())
    };
    assert!(receive("optional").is_ok());
    for bad in [
        "optional other",
        "optional optional=1",
        "optional=1 optional",
        "a-b",
        "proof",
        "beta",
        "omega",
        "l",
        "initivexpand2",
    ] {
        assert!(matches!(receive(bad), Err(Failure::Protocol)));
    }
}

use super::*;

pub(super) fn retry(
    driver: &RefCell<TestDriver>,
    lab: &Lab,
    control: &mut Control<&RefCell<TestDriver>, MockAudio, Time>,
) -> Context {
    let old = control.snapshot().context;
    dispatch(driver, lab, control, 3, Update::Lost);
    lab.identity.take();
    let candidate = Context::new(old.server, old.identity, id(4));
    start_next(&mut driver.borrow_mut(), lab, old, candidate);
    candidate
}

fn queue_failure(lab: &Lab, reason: Failure) {
    let origin = FailureOrigin::Setup(lab.setup.get().unwrap());
    lab.frame.set(Some(Err((origin, reason))));
}

#[test]
fn failed_authentication_key_lookup_releases_the_unadmitted_connection() {
    let (mut driver, lab, _) = start();
    verify(&mut driver, &lab);
    let locked = MockKey {
        locked: true,
        ..keys()
    };
    assert_eq!(
        driver.authenticate(context(), &locked),
        Err(Failure::Authentication)
    );
    assert_eq!(driver.phase(), Phase::Closed);
    assert_eq!(lab.identity.get(), None);
    assert_eq!(lab.frame_polls.get(), 0);
    assert_eq!(lab.quits.get(), 0);
    assert_eq!(lab.live.get(), 0);
    let next = Context::new(context().server, context().identity, id(4));
    assert_eq!(driver.start(next, None), Err(Failure::Authentication));
    assert_eq!(lab.resolutions.get(), 1);
}

#[test]
fn cancelling_an_admitted_setup_keeps_a_queued_terminal_denial() {
    let (mut driver, lab, _) = start();
    synchronize(&mut driver, &lab);
    queue_failure(&lab, Failure::Banned);
    for _ in 0..2 {
        assert_eq!(driver.cancel_setup(context()), Ok(Phase::Closed));
    }
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.quits.get(), 0);
    assert_eq!(
        driver.poll(),
        Some((context(), Event::Failed(Failure::Banned)))
    );
    assert_eq!(driver.poll(), None);
    let next = Context::new(context().server, context().identity, id(4));
    assert_eq!(driver.start(next, None), Err(Failure::Banned));
    assert_eq!(lab.resolutions.get(), 1);
}

#[test]
fn retry_ban_survives_the_final_poll_even_at_the_setup_deadline() {
    for at_deadline in [true, false] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let old = control.snapshot().context;
        let candidate = retry(&driver, &lab, &mut control);
        queue_failure(&lab, Failure::Banned);
        if at_deadline {
            time.0.set(SETUP_TIMEOUT_MS - 1);
            lab.expire_on_callback.set(Some(time));
        }
        let result = Driver::reconnect(&driver, candidate, &keys(), &mut control);
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((candidate, Event::Failed(Failure::Banned)))
        );
        assert_eq!(result, Err(Error::Closed));
        assert_eq!(control.snapshot().context, old);
        assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
        assert_eq!(control.snapshot().view.channel, None);
        assert_eq!(driver.borrow().owner, Some(old));
        assert_eq!(driver.borrow().phase(), Phase::Closed);
        assert_eq!(driver.borrow_mut().poll(), None);
        let next = Context::new(old.server, old.identity, id(5));
        assert_eq!(control.reconnect(next, id(4), &keys()), Err(Error::Closed));
        assert!(driver.borrow_mut().start(next, None).is_err());
        assert_eq!(lab.resolutions.get(), 2);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 0);
    }
}

#[test]
fn an_expired_setup_token_cannot_make_a_retry_timeout_terminal() {
    let (driver, lab, time) = connected();
    let mut control = client(&driver, time.clone());
    let expired = FailureOrigin::Setup(lab.setup.get().unwrap());
    let candidate = retry(&driver, &lab, &mut control);
    let before = control.snapshot();
    lab.frame.set(Some(Err((expired, Failure::Banned))));
    time.0.set(SETUP_TIMEOUT_MS - 1);
    lab.expire_on_callback.set(Some(time));
    assert_eq!(
        Driver::reconnect(&driver, candidate, &keys(), &mut control),
        Err(Error::Closed)
    );
    assert_eq!(control.snapshot(), before);
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
    assert_eq!(lab.live.get(), 0);
    let next = Context::new(id(1), id(2), id(5));
    start_next(&mut driver.borrow_mut(), &lab, candidate, next);
    Driver::reconnect(&driver, next, &keys(), &mut control).unwrap();
}

#[test]
fn initial_ban_rejects_ready_without_issuing_a_control() {
    for at_deadline in [false, true] {
        let (driver, lab, time) = connected();
        queue_failure(&lab, Failure::Banned);
        if at_deadline {
            time.0.set(SETUP_TIMEOUT_MS - 1);
            lab.expire_on_callback.set(Some(time.clone()));
        }
        let result = Driver::ready(&driver, context(), &keys(), MockAudio::default(), time);
        assert!(matches!(result, Err(Error::Closed)));
        assert_eq!(driver.borrow().owner, None);
        assert_eq!(driver.borrow().phase(), Phase::Closed);
        assert_eq!(
            driver.borrow_mut().enqueue(send(context(), 1)),
            Err(Error::Closed)
        );
        assert_eq!(lab.sent.get(), None);
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((context(), Event::Failed(Failure::Banned)))
        );
        assert_eq!(driver.borrow_mut().poll(), None);
        assert_eq!(lab.quits.get(), 0);
        assert_eq!(lab.live.get(), 0);
    }
}

#[test]
fn stale_room_quit_releases_the_peer_only_after_async_drain() {
    let (driver, lab, time) = connected();
    frame(
        &lab,
        context(),
        3,
        Incoming::Update(Update::Placement(id(5))),
    );
    let rejected = Control::ready(
        context(),
        id(4),
        &keys(),
        driver.into_inner(),
        MockAudio::default(),
        time,
    )
    .err()
    .expect("the synchronized room is stale");
    assert_eq!(rejected.error, Error::WrongTarget);
    let mut driver = rejected.transport;
    assert_eq!(driver.phase(), Phase::Closing);
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.quit_polls.get(), 1);
    assert!(!lab.peer_released.get());
    assert_eq!(lab.live.get(), 1);
    driver.disconnect(context());
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.quit_polls.get(), 2);
    assert!(lab.peer_released.get());
    assert_eq!(driver.phase(), Phase::Closed);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.quits.get(), 1);
}

#[test]
fn setup_queue_exhaustion_stops_inspection_and_drives_only_quit() {
    let (driver, lab, time) = connected();
    frame(&lab, context(), 2, Incoming::Synchronized(id(4)));
    lab.repeat_frame.set(true);
    let polls = lab.frame_polls.get();
    assert!(matches!(
        Driver::ready(&driver, context(), &keys(), MockAudio::default(), time),
        Err(Error::Closed)
    ));
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(lab.deadline.get(), QUIT_TIMEOUT_MS);
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((context(), Event::Failed(Failure::Protocol)))
    );
    assert!(driver.borrow().terminal_failure(context()));
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.frame_polls.get() - polls, MAX_QUEUE_POLLS);
    assert_eq!(lab.quit_polls.get(), 1);
    assert!(lab.peer_released.get());
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn rejected_retry_drains_until_cancellation_or_remaining_setup_deadline() {
    for cancel in [false, true] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let candidate = retry(&driver, &lab, &mut control);
        let before = control.snapshot();
        time.0.set(SETUP_TIMEOUT_MS - 1);
        frame(&lab, candidate, 3, Incoming::Synchronized(id(5)));
        assert_eq!(
            Driver::reconnect(&driver, candidate, &keys(), &mut control),
            Err(Error::WrongTarget)
        );
        assert_eq!(control.snapshot(), before);
        assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
        let next = Context::new(id(1), id(2), id(5));
        {
            let mut driver = driver.borrow_mut();
            assert_eq!(driver.start(next, None), Err(Failure::InvalidState));
            driver.cancel_quit(before.context);
            assert_eq!(driver.phase(), Phase::Closing);
            assert_eq!(driver.poll(), None);
            if cancel {
                driver.cancel_quit(candidate);
                driver.cancel_quit(candidate);
            } else {
                time.0.set(SETUP_TIMEOUT_MS);
            }
            assert_eq!(driver.poll(), None);
            assert_eq!(driver.phase(), Phase::Closed);
            assert_eq!(lab.quit_polls.get(), 1);
            assert_eq!(lab.quits.get(), 1);
            assert_eq!(lab.live.get(), 0);
            start_next(&mut driver, &lab, candidate, next);
        }
        Driver::reconnect(&driver, next, &keys(), &mut control).unwrap();
        assert_eq!(control.snapshot().context.epoch, next.epoch);
    }
}

#[test]
fn retry_link_loss_never_publishes_ready_and_allows_a_fresh_epoch() {
    for bound in [false, true] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time);
        let candidate = retry(&driver, &lab, &mut control);
        let before = control.snapshot();
        if bound {
            lab.updates_on_bind.borrow_mut().push(Update::Lost);
        } else {
            queue_failure(&lab, Failure::Lost);
        }
        assert_eq!(
            Driver::reconnect(&driver, candidate, &keys(), &mut control),
            Err(Error::Closed)
        );
        assert_eq!(control.snapshot(), before);
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((candidate, Event::Failed(Failure::Lost)))
        );
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 0);
        let next = Context::new(id(1), id(2), id(5));
        start_next(&mut driver.borrow_mut(), &lab, candidate, next);
        Driver::reconnect(&driver, next, &keys(), &mut control).unwrap();
        assert_eq!(control.snapshot().context.epoch, next.epoch);
    }
}

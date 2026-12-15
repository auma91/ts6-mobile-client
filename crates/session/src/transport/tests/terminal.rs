use super::*;

const DENIALS: [Failure; 5] = [
    Failure::Authentication,
    Failure::Banned,
    Failure::Kicked,
    Failure::TrustChanged,
    Failure::Protocol,
];

fn deny(lab: &Lab, origin: FailureOrigin, reason: Failure) {
    lab.queued.borrow_mut().push_back(Err((origin, reason)));
}

fn setup(lab: &Lab) -> FailureOrigin {
    FailureOrigin::Setup(lab.setup.get().unwrap())
}

fn retired(driver: &mut TestDriver, lab: &Lab, candidate: Context, reason: Failure) {
    assert_eq!(driver.phase(), Phase::Closed);
    assert!(driver.terminal_failure(candidate));
    assert_eq!(driver.poll(), None);
    let resolutions = lab.resolutions.get();
    let next = Context::new(
        candidate.server,
        candidate.identity,
        id(candidate.epoch.get() + 1),
    );
    assert_eq!(driver.start(next, None), Err(reason));
    assert_eq!(lab.resolutions.get(), resolutions);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn synchronous_and_polled_setup_denials_retire_even_when_returning_at_deadline() {
    for reason in DENIALS {
        for expired in [false, true] {
            for stage in [
                Phase::Closed,
                Phase::Resolving,
                Phase::AwaitingApproval,
                Phase::Verifying,
                Phase::Verified,
                Phase::Authenticating,
            ] {
                let lab = Rc::new(Lab::default());
                let time = Time::default();
                let mut driver = TestDriver::new(lab.clone(), time.clone());
                if stage != Phase::Closed {
                    driver
                        .start(context(), NonZeroU16::new(address().port()))
                        .unwrap();
                }
                if matches!(stage, Phase::AwaitingApproval | Phase::Verifying) {
                    resolve(&mut driver, &lab);
                    if stage == Phase::Verifying {
                        driver.approve(context(), address()).unwrap();
                    }
                }
                if matches!(stage, Phase::Verified | Phase::Authenticating) {
                    verify(&mut driver, &lab);
                    if stage == Phase::Authenticating {
                        driver.authenticate(context(), &keys()).unwrap();
                    }
                }
                if expired {
                    if stage != Phase::Closed {
                        time.0.set(SETUP_TIMEOUT_MS - 1);
                    }
                    lab.expire_on_callback.set(Some(time));
                }
                lab.setup_error.set(Some(reason));
                let result = match stage {
                    Phase::Closed => driver.start(context(), None),
                    Phase::AwaitingApproval => driver.approve(context(), address()),
                    Phase::Verified => driver.authenticate(context(), &keys()),
                    _ => {
                        match stage {
                            Phase::Resolving => lab.resolved.set(Some(Err(reason))),
                            Phase::Verifying => lab.peer.set(Some(Err(reason))),
                            Phase::Authenticating => deny(&lab, setup(&lab), reason),
                            _ => unreachable!(),
                        }
                        assert_eq!(
                            driver.poll(),
                            Some((context(), Event::Failed(reason))),
                            "{stage:?}"
                        );
                        retired(&mut driver, &lab, context(), reason);
                        continue;
                    }
                };
                assert_eq!(result, Err(reason), "{stage:?}");
                retired(&mut driver, &lab, context(), reason);
            }
        }
    }
}

#[test]
fn retry_denial_wins_over_stale_room_bound_update_and_transient_loss() {
    for reason in DENIALS {
        for expired in [false, true] {
            for prefix in [
                Update::Placement(id(5)),
                Update::MoveConfirmed(id(1), id(5)),
                Update::Permissions(id(4), Permissions::default()),
                Update::Lost,
            ] {
                let (driver, lab, time) = connected();
                let mut control = client(&driver, time.clone());
                let old = control.snapshot().context;
                let candidate = handoff::retry(&driver, &lab, &mut control);
                if matches!(prefix, Update::Placement(_) | Update::MoveConfirmed(..)) {
                    frame(&lab, candidate, 3, Incoming::Update(prefix));
                } else {
                    lab.updates_on_bind.borrow_mut().push(prefix);
                    lab.failure_on_bind.set(Some(reason));
                }
                deny(&lab, FailureOrigin::Bound(old), Failure::Protocol);
                if lab.failure_on_bind.get().is_none() {
                    deny(&lab, setup(&lab), reason);
                }
                if expired {
                    time.0.set(SETUP_TIMEOUT_MS - 1);
                    lab.expire_on_callback.set(Some(time));
                }
                assert_eq!(
                    Driver::reconnect(&driver, candidate, &keys(), &mut control),
                    Err(Error::Closed),
                    "{prefix:?}"
                );
                assert_eq!(control.snapshot().context, old);
                assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
                assert_eq!(driver.borrow().owner, Some(old));
                assert_eq!(lab.quits.get(), 0);
                assert_eq!(
                    driver.borrow_mut().poll(),
                    Some((candidate, Event::Failed(reason)))
                );
                retired(&mut driver.borrow_mut(), &lab, candidate, reason);
            }
        }
    }
}

#[test]
fn expired_setup_and_failed_key_work_retain_only_the_candidate_denial() {
    enum Gate {
        Poll,
        Placement,
        Preflight,
        Unlock,
        FailedUnlock,
        Bind,
    }
    for gate in [
        Gate::Poll,
        Gate::Placement,
        Gate::Preflight,
        Gate::Unlock,
        Gate::FailedUnlock,
        Gate::Bind,
    ] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let old = control.snapshot().context;
        let candidate = handoff::retry(&driver, &lab, &mut control);
        frame(&lab, candidate, 3, Incoming::Synchronized(id(5)));
        deny(&lab, FailureOrigin::Bound(old), Failure::Authentication);
        deny(&lab, setup(&lab), Failure::Kicked);
        time.0.set(SETUP_TIMEOUT_MS - 1);
        if matches!(gate, Gate::Poll | Gate::Placement | Gate::Preflight) {
            time.0.set(SETUP_TIMEOUT_MS);
        }
        let result = match gate {
            Gate::Preflight => control.reconnect(candidate, id(4), &keys()),
            Gate::Unlock | Gate::FailedUnlock => {
                let key = SlowKey {
                    time: &time,
                    candidate,
                    result: if matches!(gate, Gate::Unlock) {
                        Ok(candidate.identity)
                    } else {
                        Err(Error::KeyUnavailable)
                    },
                };
                control.reconnect(candidate, id(4), &key)
            }
            Gate::Poll => {
                assert_eq!(
                    driver.borrow_mut().poll(),
                    Some((candidate, Event::Failed(Failure::Kicked)))
                );
                Driver::reconnect(&driver, candidate, &keys(), &mut control)
            }
            Gate::Placement | Gate::Bind => {
                if matches!(gate, Gate::Bind) {
                    lab.expire_on_bind.set(Some(time));
                }
                Driver::reconnect(&driver, candidate, &keys(), &mut control)
            }
        };
        assert_eq!(result, Err(Error::Closed));
        assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
        assert_eq!(control.snapshot().context, old);
        assert_eq!(lab.quits.get(), 0);
        if !matches!(gate, Gate::Poll) {
            assert_eq!(
                driver.borrow_mut().poll(),
                Some((candidate, Event::Failed(Failure::Kicked)))
            );
        }
        retired(&mut driver.borrow_mut(), &lab, candidate, Failure::Kicked);
    }
}

#[test]
fn owned_denial_survives_loss_teardown_and_closed_send() {
    enum Path {
        Send,
        Timeout,
        Loss,
        Error,
        LateSetup,
    }
    for path in [
        Path::Send,
        Path::Timeout,
        Path::Loss,
        Path::Error,
        Path::LateSetup,
    ] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let scope = control.snapshot().context;
        let bound = FailureOrigin::Bound(scope);
        match path {
            Path::Error => deny(&lab, bound, Failure::Lost),
            Path::LateSetup => frame(&lab, context(), 3, Incoming::Synchronized(id(5))),
            _ => frame(&lab, scope, 3, Incoming::Update(Update::Lost)),
        }
        deny(&lab, FailureOrigin::Bound(context()), Failure::Kicked);
        deny(&lab, setup(&lab), Failure::Timeout);
        deny(&lab, bound, Failure::Banned);
        deny(&lab, setup(&lab), Failure::Authentication);
        match path {
            Path::Send => {
                lab.reject.set(Some(Error::Closed));
                assert_eq!(control.submit(send(scope, 1)), Err(Error::Closed));
                assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
            }
            Path::Timeout => {
                control
                    .submit(command(scope, 1, Intent::Move(id(5))))
                    .unwrap();
                time.0.set(ACK_TIMEOUT_MS);
                control.tick();
                assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
            }
            _ => {}
        }
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((scope, Event::Failed(Failure::Banned)))
        );
        retired(&mut driver.borrow_mut(), &lab, scope, Failure::Banned);
        assert_eq!(lab.quits.get(), 0);
    }
}

#[test]
fn terminal_quit_results_survive_the_last_millisecond() {
    for polled in [false, true] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let candidate = handoff::retry(&driver, &lab, &mut control);
        frame(&lab, candidate, 3, Incoming::Synchronized(id(5)));
        time.0.set(SETUP_TIMEOUT_MS - 1);
        if !polled {
            lab.quit_error.set(Some(Failure::TrustChanged));
            lab.expire_on_quit.set(Some(time.clone()));
        }
        let result = Driver::reconnect(&driver, candidate, &keys(), &mut control);
        if polled {
            assert_eq!(result, Err(Error::WrongTarget));
            lab.drained.set(Some(Err(Failure::TrustChanged)));
            lab.expire_on_callback.set(Some(time));
        } else {
            assert_eq!(result, Err(Error::Closed));
            assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
        }
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((candidate, Event::Failed(Failure::TrustChanged)))
        );
        retired(
            &mut driver.borrow_mut(),
            &lab,
            candidate,
            Failure::TrustChanged,
        );
        assert_eq!(lab.quits.get(), 1);
        assert_eq!(lab.quit_polls.get(), usize::from(polled));
    }
}

#[test]
fn handoff_buffers_bound_updates_in_order_and_ignores_foreign_denials() {
    let (driver, lab, time) = connected();
    deny(&lab, FailureOrigin::Bound(context()), Failure::Banned);
    let updates = [
        Update::Placement(id(4)),
        Update::Permissions(id(4), Permissions::default()),
    ];
    lab.updates_on_bind.borrow_mut().extend(updates);
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    for (index, update) in updates.into_iter().enumerate() {
        let sequence = 3 + index as u64;
        assert_eq!(control.submit(send(scope, 1)), Err(Error::NotReady));
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((scope, Event::Update(sequence, update)))
        );
        control.update(scope, sequence, update).unwrap();
    }
    control.submit(send(scope, 1)).unwrap();
}

#[test]
fn late_collection_of_overflow_failure_releases_expired_quit() {
    let (driver, lab, time) = connected();
    frame(&lab, context(), 3, Incoming::Synchronized(id(5)));
    lab.repeat_frame.set(true);
    let rejected = Control::ready(
        context(),
        id(4),
        &keys(),
        driver.into_inner(),
        MockAudio::default(),
        time.clone(),
    )
    .err()
    .unwrap();
    assert_eq!(rejected.error, Error::Closed);
    let mut driver = rejected.transport;
    assert_eq!(driver.phase(), Phase::Closing);
    time.0.set(QUIT_TIMEOUT_MS);
    assert_eq!(
        driver.poll(),
        Some((context(), Event::Failed(Failure::Protocol)))
    );
    assert_eq!(lab.quit_polls.get(), 0);
    assert_eq!(lab.quits.get(), 1);
    retired(&mut driver, &lab, context(), Failure::Protocol);
}

#[test]
fn last_inspectable_denial_wins_and_overflow_retires_without_retry() {
    for closed_send in [false, true] {
        for overflow in [false, true] {
            let (driver, lab, time) = connected();
            let mut control = client(&driver, time);
            let context = if closed_send {
                control.snapshot().context
            } else {
                handoff::retry(&driver, &lab, &mut control)
            };
            let polls = lab.frame_polls.get();
            for _ in 0..MAX_QUEUE_POLLS - 1 + usize::from(overflow) {
                deny(
                    &lab,
                    FailureOrigin::Bound(super::context()),
                    Failure::Kicked,
                );
            }
            deny(&lab, setup(&lab), Failure::Banned);
            let result = if closed_send {
                lab.reject.set(Some(Error::Closed));
                control.submit(send(context, 1))
            } else {
                Driver::reconnect(&driver, context, &keys(), &mut control)
            };
            assert_eq!(result, Err(Error::Closed));
            assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
            let reason = if overflow {
                Failure::Protocol
            } else {
                Failure::Banned
            };
            assert_eq!(
                driver.borrow_mut().poll(),
                Some((context, Event::Failed(reason)))
            );
            assert_eq!(lab.frame_polls.get() - polls, MAX_QUEUE_POLLS);
            if overflow && !closed_send {
                assert_eq!(driver.borrow().phase(), Phase::Closing);
                lab.drained.set(Some(Ok(())));
                assert_eq!(driver.borrow_mut().poll(), None);
            }
            retired(&mut driver.borrow_mut(), &lab, context, reason);
        }
    }
}

#[test]
fn failed_authentication_checks_queued_denials_and_allows_only_transient_retry() {
    for (returned, queued, expected) in [
        (Some(Failure::Lost), None, Failure::Lost),
        (Some(Failure::Lost), Some(Failure::Banned), Failure::Banned),
        (
            Some(Failure::Authentication),
            Some(Failure::Kicked),
            Failure::Authentication,
        ),
        (None, Some(Failure::Kicked), Failure::Kicked),
    ] {
        let (mut driver, lab, time) = start();
        verify(&mut driver, &lab);
        lab.setup_error.set(returned);
        lab.failure_on_auth.set(queued);
        if returned.is_none() {
            time.0.set(SETUP_TIMEOUT_MS - 1);
            lab.expire_on_callback.set(Some(time));
        }
        assert_eq!(driver.authenticate(context(), &keys()), Err(expected));
        assert_eq!(lab.live.get(), 0);
        if expected.is_terminal() {
            retired(&mut driver, &lab, context(), expected);
        } else {
            lab.identity.take();
            start_next(
                &mut driver,
                &lab,
                context(),
                Context::new(id(1), id(2), id(4)),
            );
        }
    }
}

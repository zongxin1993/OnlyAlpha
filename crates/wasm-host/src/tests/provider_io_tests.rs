use super::*;
use std::{
    pin::Pin,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

#[test]
fn installer_supplies_finite_nonempty_pem_bundles() {
    assert!(ExplicitTlsRoots::new(vec![]).is_err());
    assert!(ExplicitTlsRoots::new(vec![vec![]]).is_err());
    assert!(ExplicitTlsRoots::new(vec![vec![1]; 65]).is_err());
    assert!(ExplicitTlsRoots::new(vec![vec![1; 1024 * 1024 + 1]]).is_err());
    let roots =
        ExplicitTlsRoots::new(vec![b"first bundle".to_vec(), b"second bundle".to_vec()]).unwrap();
    assert_eq!(
        roots.bundles(),
        [b"first bundle".to_vec(), b"second bundle".to_vec()]
    );
}

#[derive(Default)]
struct Clock(AtomicU64);

impl IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn received_at_ns(&self) -> i64 {
        self.monotonic_ns() as i64
    }
    fn until(&self, deadline: u64) -> impl Future<Output = ()> {
        poll_fn(move |_| {
            if self.monotonic_ns() >= deadline {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
    }
}

#[derive(Default)]
struct Driver {
    start: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    ready: Arc<AtomicBool>,
    request: Option<TransportRequest>,
}

struct Pending {
    dropped: Arc<AtomicUsize>,
    ready: Arc<AtomicBool>,
    result: Option<TransportResponse>,
}

impl Future for Pending {
    type Output = TransportResponse;
    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        if self.ready.load(Ordering::SeqCst) {
            Poll::Ready(self.result.take().expect("single response"))
        } else {
            Poll::Pending
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl TransportDriver for Driver {
    type Response = Pending;

    fn start_read(&mut self, request: &TransportRequest, _: u64, limit: usize) -> Result<Pending> {
        self.start.fetch_add(1, Ordering::SeqCst);
        self.request = Some(request.clone());
        Ok(Pending {
            dropped: Arc::clone(&self.dropped),
            ready: Arc::clone(&self.ready),
            result: Some(TransportResponse::Http(Response {
                status: 429,
                received_at_ns: 2,
                retry_after_ms: Some(5),
                bytes: vec![1; limit.min(3)],
            })),
        })
    }
    fn release_stream(&mut self, _: u64) {}
}

fn routes() -> Routes {
    Routes::new([Route {
        key: "history".into(),
        host: "fixture.invalid".into(),
        port: 443,
        path: "/spot/history".into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: vec!["symbol".into()],
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    }])
    .unwrap()
}

fn budget(timeout_ns: u64) -> IoBudget {
    IoBudget {
        timeout_ns,
        requests: 4,
        request_bytes: 64,
        response_bytes: 3,
        output_bytes: 3,
        streams: 1,
    }
}

fn request(id: u32, route: &str, query: &[(&str, &str)]) -> wit::Request {
    wit::Request {
        id,
        effect: wit::TransportEffect::Http(wit::HttpRequest {
            route: route.into(),
            method: Method::Get,
            query: query
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
            body: Vec::new(),
        }),
    }
}

#[test]
fn actual_request_is_frozen_and_repeated_parameters_never_reach_driver() {
    let routes = routes();
    let queue = TransportQueue::new(1, 1).unwrap();
    let clock = Clock::default();
    let mut driver = Driver::default();
    driver.ready.store(true, Ordering::SeqCst);
    let start = Arc::clone(&driver.start);
    let mut operation = OperationIo::open(
        &mut driver,
        &clock,
        &routes,
        &queue,
        Lease::default(),
        RouteUse::SourceRead,
        budget(5),
    )
    .unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    for invalid in [
        request(1, "https://other.invalid/path", &[]),
        request(2, "history", &[("symbol", "A"), ("symbol", "B")]),
    ] {
        let mut attempt = pin!(operation.exchange(invalid, Driver::start_read));
        assert!(matches!(
            attempt.as_mut().poll(&mut cx),
            Poll::Ready(Err(_))
        ));
    }
    assert_eq!(start.load(Ordering::SeqCst), 0);
    let mut attempt = pin!(operation.exchange(
        request(3, "history", &[("symbol", "A/B &")]),
        Driver::start_read
    ));
    let Poll::Ready(Ok((Some(TransportRequest::Http(http)), result))) =
        attempt.as_mut().poll(&mut cx)
    else {
        panic!("expected HTTP response")
    };
    assert_eq!(http.query(), "symbol=A%2FB%20%26");
    assert_eq!(http.route().path, "/spot/history");
    assert!(matches!(
        result.outcome,
        wit::TransportResult::Http(Response {
            status: 429,
            retry_after_ms: Some(5),
            ..
        })
    ));
    assert_eq!(start.load(Ordering::SeqCst), 1);
}

#[test]
fn queued_deadline_and_inflight_revocation_cancel_without_extra_handoff() {
    let routes = routes();
    let queue = TransportQueue::new(1, 2).unwrap();
    let clock = Clock::default();
    let lease = Lease::default();
    let mut first = Driver::default();
    let mut second = Driver::default();
    let first_start = Arc::clone(&first.start);
    let first_drop = Arc::clone(&first.dropped);
    let second_start = Arc::clone(&second.start);
    let mut running = OperationIo::open(
        &mut first,
        &clock,
        &routes,
        &queue,
        lease.clone(),
        RouteUse::SourceRead,
        budget(10),
    )
    .unwrap();
    let mut queued = OperationIo::open(
        &mut second,
        &clock,
        &routes,
        &queue,
        Lease::default(),
        RouteUse::SourceRead,
        budget(5),
    )
    .unwrap();
    let mut first = pin!(running.exchange(request(0, "history", &[]), Driver::start_read));
    let mut second = pin!(queued.exchange(request(0, "history", &[]), Driver::start_read));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert!(second.as_mut().poll(&mut cx).is_pending());
    assert_eq!(first_start.load(Ordering::SeqCst), 1);
    assert_eq!(second_start.load(Ordering::SeqCst), 0);
    clock.0.store(5, Ordering::SeqCst);
    assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(Err(_))));
    assert_eq!(second_start.load(Ordering::SeqCst), 0);
    lease.revoke().unwrap();
    assert!(matches!(first.as_mut().poll(&mut cx), Poll::Ready(Err(_))));
    assert_eq!(first_drop.load(Ordering::SeqCst), 1);
}

#[test]
fn deadline_issued_before_io_and_revocation_during_prepare_block_handoff() {
    let routes = routes();
    let queue = TransportQueue::new(1, 1).unwrap();
    let clock = Clock::default();
    let lease = Lease::default();
    let mut driver = Driver::default();
    let start = Arc::clone(&driver.start);
    clock.0.store(5, Ordering::SeqCst);
    assert!(
        OperationIo::open_ending(
            &mut driver,
            &clock,
            &routes,
            &queue,
            lease.clone(),
            RouteUse::SourceRead,
            budget(30),
            5
        )
        .is_err()
    );
    let mut operation = OperationIo::open_ending(
        &mut driver,
        &clock,
        &routes,
        &queue,
        lease.clone(),
        RouteUse::SourceRead,
        budget(30),
        7,
    )
    .unwrap();
    let preparation_ready = AtomicBool::new(false);
    let mut attempt = pin!(operation.exchange_staged(
        request(1, "history", &[]),
        |_, _, _, _| {
            Ok(poll_fn(|_| {
                if preparation_ready.load(Ordering::SeqCst) {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            }))
        },
        |driver, request, deadline, limit, ()| driver.start_read(request, deadline, limit)
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(attempt.as_mut().poll(&mut cx).is_pending());
    lease.revoke().unwrap();
    preparation_ready.store(true, Ordering::SeqCst);
    assert!(matches!(
        attempt.as_mut().poll(&mut cx),
        Poll::Ready(Err(_))
    ));
    assert_eq!(start.load(Ordering::SeqCst), 0);
}

#[test]
fn authentication_fields_cannot_overlap_component_controlled_query() {
    let mut route = routes().0.into_values().next().unwrap();
    route.credential = Some("fixture-v1".into());
    route.authentication.query.push("SYMBOL".into());
    assert!(Routes::new([route]).is_err());
}

#[test]
fn a_transport_retry_wait_observes_revocation_and_the_original_deadline_without_using_queue_slots()
{
    let routes = routes();
    let queue = TransportQueue::new(1, 1).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    for revoke in [false, true] {
        let clock = Clock::default();
        let lease = Lease::default();
        let mut driver = Driver::default();
        let operation = OperationIo::open_ending(
            &mut driver,
            &clock,
            &routes,
            &queue,
            lease.clone(),
            RouteUse::SourceRead,
            budget(30),
            5,
        )
        .unwrap();
        {
            let mut wait = pin!(operation.wait_until(7));
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            assert!(queue.0.lock().unwrap().waiting.is_empty());
            assert_eq!(queue.0.lock().unwrap().active, 0);
            let expected = if revoke {
                lease.revoke().unwrap();
                "WASM_IO_REVOKED"
            } else {
                clock.0.store(5, Ordering::SeqCst);
                "WASM_IO_TIMEOUT"
            };
            let Poll::Ready(Err(error)) = wait.as_mut().poll(&mut cx) else {
                panic!("transport wait must stop");
            };
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(lease.0.lock().unwrap().waiting.is_empty());
    }
}

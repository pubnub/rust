//! Event Engine module

use async_channel::Sender;
use log::error;
use spin::rwlock::RwLock;

use crate::{core::runtime::Runtime, lib::alloc::sync::Arc};

#[doc(inline)]
pub(crate) use effect::Effect;
pub(crate) mod effect;

#[doc(inline)]
pub(crate) use effect_dispatcher::EffectDispatcher;
pub(crate) mod effect_dispatcher;

#[doc(inline)]
pub(crate) use effect_handler::EffectHandler;
pub(crate) mod effect_handler;

#[doc(inline)]
pub(crate) use effect_invocation::EffectInvocation;
pub(crate) mod effect_invocation;

#[doc(inline)]
pub(crate) use event::Event;
pub(crate) mod event;

#[doc(inline)]
pub(crate) use state::State;
pub(crate) mod state;

#[doc(inline)]
pub(crate) use transition::Transition;
pub(crate) mod transition;

#[doc(inline)]
pub(crate) use cancel::CancellationTask;
pub(crate) mod cancel;

/// State machine's event engine.
///
/// [`EventEngine`] is the core of state machines used in PubNub client and
/// manages current system state and handles external events.
#[derive(Debug)]
pub(crate) struct EventEngine<S, EH, EF, EI>
where
    EI: EffectInvocation<Effect = EF> + Send + Sync,
    EH: EffectHandler<EI, EF>,
    EF: Effect<Invocation = EI>,
    S: State<State = S, Invocation = EI> + Send + Sync,
{
    /// Effects dispatcher.
    ///
    /// Dispatcher responsible for effects invocation processing.
    effect_dispatcher: Arc<EffectDispatcher<EH, EF, EI>>,

    /// `Effect invocation` submission channel.
    ///
    /// Channel is used to submit `invocations` for new effects execution. It is
    /// unbounded because invocations can be submitted from the thread which
    /// should handle them, and waiting for free space there never ends.
    effect_dispatcher_channel: Sender<EI>,

    /// Current event engine state.
    current_state: RwLock<S>,

    /// Number of submitted invocations which cancel managed effects.
    ///
    /// Changed only while `current_state` is locked for writing.
    cancellations: RwLock<usize>,

    /// Whether Event Engine still active.
    ///
    /// Event Engine can be used as long as it is active.  
    ///
    /// > Note: Activity can be changed in case of whole stack termination. Can
    /// > be in case of call to unsubscribe all.
    active: RwLock<bool>,
}

impl<S, EH, EF, EI> EventEngine<S, EH, EF, EI>
where
    S: State<State = S, Invocation = EI> + Send + Sync + 'static,
    EH: EffectHandler<EI, EF> + Send + Sync + 'static,
    EF: Effect<Invocation = EI> + 'static,
    EI: EffectInvocation<Effect = EF> + Send + Sync + 'static,
{
    /// Create [`EventEngine`] with initial state for state machine.
    pub fn new<R>(handler: EH, state: S, runtime: R) -> Arc<Self>
    where
        R: Runtime + 'static,
    {
        let (channel_tx, channel_rx) = async_channel::unbounded::<EI>();
        let effect_dispatcher = Arc::new(EffectDispatcher::new(handler, channel_rx));

        let engine = Arc::new(EventEngine {
            effect_dispatcher,
            effect_dispatcher_channel: channel_tx,
            current_state: RwLock::new(state),
            cancellations: RwLock::new(0),
            active: RwLock::new(true),
        });

        engine.start(runtime);

        engine
    }

    /// Retrieve current engine state.
    pub(crate) fn current_state(&self) -> S {
        (*self.current_state.read()).clone()
    }

    /// Process external event.
    ///
    /// Process event passed to the system and perform required transitions to
    /// new state if required.
    pub fn process(&self, event: &EI::Event) {
        self.process_effect_event(event, None);
    }

    /// Process event which may come from a managed effect.
    ///
    /// Managed effect can complete at the moment when it is cancelled. Its event
    /// is ignored if there were more than `cancellations` by now, because it
    /// would be taken for the event of the effect which replaced it.
    fn process_effect_event(&self, event: &EI::Event, cancellations: Option<usize>) {
        if !*self.active.read() {
            log::debug!("Can't process events because the event engine is not active.");
            return;
        };

        log::debug!("Processing event: {}", event.id());

        // State should stay locked until invocations are submitted. Otherwise,
        // events processed at the same time can overwrite each other's state and
        // submit their invocations in the wrong order.
        let mut current_state = self.current_state.write();
        if cancellations.is_some_and(|cancellations| cancellations != *self.cancellations.read()) {
            log::debug!("Ignoring event of cancelled effect: {}", event.id());
            return;
        }

        if let Some(transition) = current_state.transition(event) {
            if let Some(state) = transition.state {
                *current_state = state;
            }

            transition
                .invocations
                .into_iter()
                .for_each(|invocation| self.submit_invocation(invocation));
        }
    }

    /// Submit effect invocation to the effects dispatcher.
    ///
    /// This call never blocks.
    fn submit_invocation(&self, invocation: EI) {
        if invocation.is_cancelling() {
            *self.cancellations.write() += 1;
        }

        if let Err(error) = self.effect_dispatcher_channel.try_send(invocation) {
            error!("Unable dispatch invocation: {error}")
        }
    }

    /// Start state machine.
    ///
    /// This method is used to start state machine and perform initial State
    /// transition.
    fn start<R>(self: &Arc<Self>, runtime: R)
    where
        R: Runtime + 'static,
    {
        let engine_clone = self.clone();
        let dispatcher = self.effect_dispatcher.clone();

        dispatcher.start(
            move |events, cancellations| {
                events
                    .iter()
                    .for_each(|event| engine_clone.process_effect_event(event, cancellations));
            },
            runtime,
        );
    }

    /// Stop state machine using specific invocation.
    ///
    /// > Note: Should be provided effect information which respond with `true`
    /// > for `is_terminating` method call.
    pub fn stop(&self, invocation: EI) {
        {
            *self.active.write() = false;
        }

        self.submit_invocation(invocation);
    }
}

#[cfg(test)]
mod should {
    use super::*;
    use crate::lib::{
        alloc::{vec, vec::Vec},
        core::future::Future,
    };

    #[derive(Debug, Clone, PartialEq)]
    enum TestState {
        NotStarted,
        Started,
        InProgress,
        Completed,
    }

    impl State for TestState {
        type State = Self;
        type Invocation = TestInvocation;
        type Event = TestEvent;

        fn enter(&self) -> Option<Vec<Self::Invocation>> {
            Some(vec![TestInvocation::One])
        }

        fn exit(&self) -> Option<Vec<Self::Invocation>> {
            Some(vec![TestInvocation::Two])
        }

        fn transition(
            &self,
            event: &<<Self as State>::Invocation as EffectInvocation>::Event,
        ) -> Option<Transition<Self::State, Self::Invocation>> {
            match event {
                TestEvent::One => {
                    if matches!(self, Self::NotStarted) {
                        Some(self.transition_to(Some(Self::Started), None))
                    } else if matches!(self, Self::Completed) {
                        Some(self.transition_to(
                            Some(Self::NotStarted),
                            Some(vec![TestInvocation::Three]),
                        ))
                    } else {
                        None
                    }
                }
                TestEvent::Two => matches!(self, Self::Started)
                    .then(|| self.transition_to(Some(Self::InProgress), None)),
                TestEvent::Three => matches!(self, Self::InProgress).then(|| {
                    self.transition_to(Some(Self::Completed), Some(vec![TestInvocation::One]))
                }),
            }
        }

        fn transition_to(
            &self,
            state: Option<Self::State>,
            invocations: Option<Vec<Self::Invocation>>,
        ) -> Transition<Self::State, Self::Invocation> {
            let on_enter_invocations = match state.clone() {
                Some(state) => state.enter().unwrap_or_default(),
                None => vec![],
            };

            Transition {
                invocations: self
                    .exit()
                    .unwrap_or_default()
                    .into_iter()
                    .chain(invocations.unwrap_or_default())
                    .chain(on_enter_invocations)
                    .collect(),
                state,
            }
        }
    }

    enum TestEvent {
        One,
        Two,
        Three,
    }

    impl Event for TestEvent {
        fn id(&self) -> &str {
            match self {
                TestEvent::One => "EVENT_ONE",
                TestEvent::Two => "EVENT_TWO",
                TestEvent::Three => "EVENT_THREE",
            }
        }
    }

    #[derive(Debug, PartialEq)]
    enum TestEffect {
        One,
        Two,
        Three,
    }

    #[async_trait::async_trait]
    impl Effect for TestEffect {
        type Invocation = TestInvocation;

        fn name(&self) -> String {
            match self {
                Self::One => "EFFECT_ONE".into(),
                Self::Two => "EFFECT_TWO".into(),
                Self::Three => "EFFECT_THREE".into(),
            }
        }

        fn id(&self) -> String {
            match self {
                Self::One => "EFFECT_ONE".into(),
                Self::Two => "EFFECT_TWO".into(),
                Self::Three => "EFFECT_THREE".into(),
            }
        }

        async fn run(&self) -> Vec<TestEvent> {
            // Do nothing.
            vec![]
        }

        fn cancel(&self) {
            // Do nothing.
        }

        fn is_cancelled(&self) -> bool {
            false
        }
    }

    enum TestInvocation {
        One,
        Two,
        Three,
    }

    impl EffectInvocation for TestInvocation {
        type Effect = TestEffect;
        type Event = TestEvent;

        fn id(&self) -> &str {
            match self {
                Self::One => "EFFECT_ONE_INVOCATION",
                Self::Two => "EFFECT_TWO_INVOCATION",
                Self::Three => "EFFECT_THREE_INVOCATION",
            }
        }

        fn is_managed(&self) -> bool {
            matches!(self, Self::Two | Self::Three)
        }

        fn is_cancelling(&self) -> bool {
            false
        }

        fn cancelling_effect(&self, _effect: &Self::Effect) -> bool {
            false
        }

        fn is_terminating(&self) -> bool {
            false
        }
    }

    struct TestEffectHandler {}

    impl EffectHandler<TestInvocation, TestEffect> for TestEffectHandler {
        fn create(&self, invocation: &TestInvocation) -> Option<TestEffect> {
            match invocation {
                TestInvocation::One => Some(TestEffect::One),
                TestInvocation::Two => Some(TestEffect::Two),
                TestInvocation::Three => Some(TestEffect::Three),
            }
        }
    }

    #[derive(Clone)]
    struct TestRuntime {}

    #[async_trait::async_trait]
    impl Runtime for TestRuntime {
        fn spawn<R>(&self, future: impl Future<Output = R> + Send + 'static)
        where
            R: Send + 'static,
        {
            tokio::spawn(future);
        }

        async fn sleep(self, delay: u64) {
            tokio::time::sleep(tokio::time::Duration::from_secs(delay)).await
        }

        async fn sleep_microseconds(self, _delay: u64) {
            // Do nothing.
        }
    }

    #[tokio::test]
    async fn set_initial_state() {
        let engine = EventEngine::new(TestEffectHandler {}, TestState::NotStarted, TestRuntime {});
        assert!(matches!(engine.current_state(), TestState::NotStarted));
    }

    #[tokio::test]
    async fn transit_to_new_state() {
        let engine = EventEngine::new(TestEffectHandler {}, TestState::NotStarted, TestRuntime {});
        engine.process(&TestEvent::One);
        assert!(matches!(engine.current_state(), TestState::Started));
    }

    #[tokio::test]
    // #[ignore = "hangs forever"]
    async fn transit_between_states() {
        let engine = EventEngine::new(TestEffectHandler {}, TestState::NotStarted, TestRuntime {});

        engine.process(&TestEvent::One);
        assert!(matches!(engine.current_state(), TestState::Started));

        engine.process(&TestEvent::Two);
        assert!(matches!(engine.current_state(), TestState::InProgress));

        engine.process(&TestEvent::Three);
        assert!(matches!(*engine.current_state.read(), TestState::Completed));

        engine.process(&TestEvent::One);
        assert!(matches!(
            *engine.current_state.read(),
            TestState::NotStarted
        ));
    }

    #[tokio::test]
    async fn not_transit_for_unexpected_event() {
        let engine = EventEngine::new(TestEffectHandler {}, TestState::NotStarted, TestRuntime {});

        engine.process(&TestEvent::One);
        assert!(matches!(engine.current_state(), TestState::Started));

        engine.process(&TestEvent::Three);
        assert!(!matches!(engine.current_state(), TestState::Completed));
        assert!(matches!(engine.current_state(), TestState::Started));
    }

    #[tokio::test]
    async fn run_effect() {
        let _engine = EventEngine::new(TestEffectHandler {}, TestState::NotStarted, TestRuntime {});
    }

    /// State which counts processed events.
    #[derive(Debug, Clone, PartialEq)]
    struct CounterState(usize);

    impl State for CounterState {
        type State = Self;
        type Invocation = TestInvocation;
        type Event = TestEvent;

        fn enter(&self) -> Option<Vec<Self::Invocation>> {
            None
        }

        fn exit(&self) -> Option<Vec<Self::Invocation>> {
            None
        }

        fn transition(&self, _event: &TestEvent) -> Option<Transition<Self, TestInvocation>> {
            self.transition_to(Some(Self(self.0 + 1)), None).into()
        }

        fn transition_to(
            &self,
            state: Option<Self>,
            _invocations: Option<Vec<TestInvocation>>,
        ) -> Transition<Self, TestInvocation> {
            // Give other threads a chance to process their events.
            std::thread::yield_now();
            Transition {
                invocations: vec![TestInvocation::One],
                state,
            }
        }
    }

    #[test]
    fn not_block_single_threaded_runtime_when_many_events_processed() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        // Separate thread lets the test fail instead of hanging.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(async {
                    let engine =
                        EventEngine::new(TestEffectHandler {}, CounterState(0), TestRuntime {});
                    (0..1000).for_each(|_| engine.process(&TestEvent::One));
                    done_tx.send(engine.current_state().0).unwrap();
                });
        });

        let processed = done_rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(processed, Ok(1000));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn not_lose_state_changes_from_concurrent_events() {
        let engine = EventEngine::new(TestEffectHandler {}, CounterState(0), TestRuntime {});

        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| (0..500).for_each(|_| engine.process(&TestEvent::One)));
            }
        });

        assert_eq!(engine.current_state().0, 2000);
    }
}

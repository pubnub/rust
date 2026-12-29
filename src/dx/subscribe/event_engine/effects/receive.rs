use futures::TryFutureExt;
use log::info;

use crate::{
    core::{event_engine::CancellationTask, PubNubError},
    dx::subscribe::{
        event_engine::{
            effects::SubscribeEffectExecutor, types::SubscriptionParams, SubscribeEvent,
            SubscriptionInput,
        },
        SubscriptionCursor,
    },
    lib::alloc::{sync::Arc, vec, vec::Vec},
};

pub(crate) async fn execute(
    input: &SubscriptionInput,
    cursor: &SubscriptionCursor,
    cancel_task: CancellationTask,
    executor: &Arc<SubscribeEffectExecutor>,
) -> Vec<SubscribeEvent> {
    info!(
        "Receive at {:?} for\nchannels: {:?}\nchannel groups: {:?}",
        cursor.timetoken,
        input.channels().unwrap_or_default(),
        input.channel_groups().unwrap_or_default()
    );

    if input.is_empty {
        return vec![SubscribeEvent::UnsubscribeAll];
    }

    executor(SubscriptionParams {
        channels: &input.channels(),
        channel_groups: &input.channel_groups(),
        cursor: Some(cursor),
        cancel_task,
    })
    .map_ok_or_else(
        |error| {
            log::error!("Receive error: {:?}", error);

            (!matches!(error, PubNubError::EffectCanceled))
                .then(|| vec![SubscribeEvent::ReceiveFailure { reason: error }])
                .unwrap_or(vec![])
        },
        |subscribe_result| {
            vec![SubscribeEvent::ReceiveSuccess {
                cursor: subscribe_result.cursor,
                messages: subscribe_result.messages,
            }]
        },
    )
    .await
}

#[cfg(test)]
mod should {
    use super::*;
    use crate::{
        core::{event_engine::CancellationSource, PubNubError},
        dx::subscribe::result::SubscribeResult,
    };
    use futures::FutureExt;

    #[tokio::test]
    async fn receive_messages() {
        let mock_receive_function: Arc<SubscribeEffectExecutor> = Arc::new(move |params| {
            assert_eq!(params.channels, &Some(vec!["ch1".to_string()]));
            assert_eq!(params.channel_groups, &Some(vec!["cg1".to_string()]));
            assert_eq!(params.cursor, Some(&Default::default()));

            async move {
                Ok(SubscribeResult {
                    cursor: Default::default(),
                    messages: vec![],
                })
            }
            .boxed()
        });

        let result = execute(
            &SubscriptionInput::new(
                &Some(vec!["ch1".to_string()]),
                &Some(vec!["cg1".to_string()]),
            ),
            &Default::default(),
            CancellationSource::new().task(),
            &mock_receive_function,
        )
        .await;

        assert!(!result.is_empty());
        assert!(matches!(
            result.first().unwrap(),
            SubscribeEvent::ReceiveSuccess { .. }
        ));
    }

    #[tokio::test]
    async fn return_receive_failure_event_on_err() {
        let mock_receive_function: Arc<SubscribeEffectExecutor> = Arc::new(move |_| {
            async move {
                Err(PubNubError::Transport {
                    details: "test".into(),
                    response: None,
                })
            }
            .boxed()
        });

        let result = execute(
            &SubscriptionInput::new(
                &Some(vec!["ch1".to_string()]),
                &Some(vec!["cg1".to_string()]),
            ),
            &Default::default(),
            CancellationSource::new().task(),
            &mock_receive_function,
        )
        .await;

        assert!(!result.is_empty());
        assert!(matches!(
            result.first().unwrap(),
            SubscribeEvent::ReceiveFailure { .. }
        ));
    }

    #[tokio::test]
    async fn return_empty_event_on_effect_cancel_err() {
        let mock_receive_function: Arc<SubscribeEffectExecutor> =
            Arc::new(move |_| async move { Err(PubNubError::EffectCanceled) }.boxed());

        let result = execute(
            &SubscriptionInput::new(
                &Some(vec!["ch1".to_string()]),
                &Some(vec!["cg1".to_string()]),
            ),
            &Default::default(),
            CancellationSource::new().task(),
            &mock_receive_function,
        )
        .await;

        assert!(result.is_empty());
    }
}

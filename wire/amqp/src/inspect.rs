//! What AMQP clients sent: Service Bus entities and the logs behind Event Hubs.

use crate::{eventhubs, servicebus, AmqpServer};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use fe2o3_amqp_types::primitives::SimpleValue;
use mcle_engine_log::LogEngine;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{CloudId, Inspector, SandboxId};

impl Inspector for AmqpServer {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        let queues = QueueEngine::new(&self.host)
            .list(sb, servicebus::PREFIX)
            .into_iter()
            .map(|(key, _)| {
                let name = key.strip_prefix(servicebus::PREFIX).unwrap_or(&key);
                Container::new(
                    Some(CloudId::AZURE),
                    "servicebus",
                    ContainerKind::Queue,
                    name,
                    key.clone(),
                )
            });
        // Event Hubs shares its logs with the Kafka protocol.
        let logs = LogEngine::new(&self.host)
            .list(sb, eventhubs::PREFIX)
            .into_iter()
            .map(|(key, _)| {
                let name = key.strip_prefix(eventhubs::PREFIX).unwrap_or(&key);
                Container::new(None, "kafka", ContainerKind::Stream, name, key.clone())
            });
        queues.chain(logs).collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        if id.starts_with(eventhubs::PREFIX) {
            return LogEngine::new(&self.host).inspect(sb, id, limit);
        }
        let mut messages = QueueEngine::new(&self.host).inspect(sb, id, limit);
        messages.iter_mut().for_each(unwrap);
        messages
    }
}

/// Service Bus queues hold whole AMQP messages; report what the sender put in one.
fn unwrap(m: &mut InspectedMessage) {
    let Some(msg) = B64
        .decode(&m.body)
        .ok()
        .and_then(|raw| servicebus::decode(&raw))
    else {
        return;
    };
    m.body = eventhubs::body_bytes(&msg.body);
    m.attributes = msg
        .application_properties
        .iter()
        .flat_map(|p| p.0.iter())
        .map(|(k, v)| {
            let value = match v {
                SimpleValue::String(s) => s.clone(),
                other => String::from_utf8_lossy(&eventhubs::simple_to_bytes(other)).into_owned(),
            };
            (k.clone(), value)
        })
        .collect();
}

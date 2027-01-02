use super::{Event, SourceError, SourceReply, Sources, Status, valid};
use editchain_core::{
    OpId, Payload,
    activity::{ItemId, Kind, NativeId, Operation, Original},
};
use editchain_store::{LogStore, SegmentStore, durable::atomic_write};
use idle_history_import::batch::DurableOpSink as _;
use std::{
    fs, io,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

impl Sources {
    fn arrival(&self, id: &str, event: &Event) -> Result<u64, SourceError> {
        // Reserve first arrival before append. Retrying after an interrupted
        // checkpoint must reproduce the exact same immutable bytes.
        let path = self.root.join(format!("receipt-{id}"));
        let hash = blake3::hash(&serde_json::to_vec(event)?)
            .to_hex()
            .to_string();
        if path.try_exists()? {
            let (prior, arrival): (String, u64) = serde_json::from_slice(&fs::read(path)?)?;
            if prior != hash {
                return Err(SourceError::EventConflict);
            }
            return Ok(arrival);
        }
        let arrival = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis(),
        )
        .map_err(io::Error::other)?;
        atomic_write(&path, &serde_json::to_vec(&(hash, arrival))?)?;
        Ok(arrival)
    }

    pub(super) fn admit(
        &self,
        state: &mut SourceReply,
        event: Event,
        sample: bool,
    ) -> Result<(), SourceError> {
        let reg = &state.registration;
        match state.status {
            Status::Connected => {}
            Status::Paused => return Err(SourceError::Paused),
            Status::Disconnected => return Err(SourceError::Disconnected),
            Status::ReviewRequired => return Err(SourceError::MembershipConflict),
        }
        if !reg.locations.contains(&event.location) || !reg.event_types.contains(&event.event_type)
        {
            return Err(SourceError::OutOfScope);
        }
        if !valid(&event.native_id) || !valid(&event.revision) || event.payload.len() > 512 * 1024 {
            return Err(SourceError::InvalidEvent);
        }
        let key = serde_json::to_vec(&(
            &state.source_id,
            &event.location,
            &event.event_type,
            &event.native_id,
            sample,
        ))?;
        let id = blake3::hash(&serde_json::to_vec(&(
            "source-event-v1",
            &key,
            &event.revision,
        ))?);
        let arrival = self.arrival(&id.to_hex(), &event)?;
        let original = Original {
            provider: reg.provider.clone(),
            format: Some("idle.source.v1".to_owned()),
            native: [
                ("source", state.source_id.clone()),
                ("native_id", event.native_id),
                ("revision", event.revision),
                ("location", event.location),
                ("event_type", event.event_type),
                ("sample", sample.to_string()),
                ("arrival_ms", arrival.to_string()),
            ]
            .into_iter()
            .map(|(kind, value)| NativeId {
                kind: kind.to_owned(),
                value,
            })
            .collect(),
            location: None,
            bytes: Payload::Inline(event.payload.into_bytes()),
            hash: None,
        };
        let mut record = Operation::new(
            OpId::from_bytes(*id.as_bytes()),
            ItemId::derive("idle.source.item.v1", &key),
            ItemId::derive("idle.source.recorder.v1", state.source_id.as_bytes()),
            Kind::Original(original),
        );
        record.time_ms = Some(event.event_ms);
        let op = record.into_op().map_err(io::Error::other)?;
        let mut writer = LogStore::new(SegmentStore::open_wait(
            &self.chain,
            Duration::from_secs(2),
        )?);
        let result = writer.append_durable(&[op]).map_err(io::Error::other)?;
        if result.conflicts != 0 {
            return Err(SourceError::EventConflict);
        }
        if !sample && result.written > 0 {
            state.automatic = Some(id.to_hex().to_string());
        }
        Ok(())
    }
}

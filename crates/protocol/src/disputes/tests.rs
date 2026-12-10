use super::*;

#[test]
fn evidence_validation_is_shared_by_json_and_scale() -> Result<(), Box<dyn std::error::Error>> {
    let hash = PayloadHash::from_bytes([7; 32]);
    for url in [
        "",
        "http://example.test/a",
        "https://user:secret@example.test/a",
        "https://example.test/\na",
    ] {
        assert!(EvidenceReference::new(url.to_owned()).is_err());
        assert!(
            serde_json::from_value::<EvidenceReference>(serde_json::json!({"url":url})).is_err()
        );
        let bytes = (url.to_owned(), hash).encode();
        assert!(EvidenceReference::decode(&mut bytes.as_slice()).is_err());
    }
    assert!(EvidenceReference::new(format!("https://example.test/{}", "x".repeat(2048))).is_err());
    let reference = EvidenceReference::new("https://example.test/artifact".to_owned())?;
    assert_eq!(
        reference,
        EvidenceReference::decode(&mut reference.encode().as_slice())?
    );
    assert_eq!(
        reference,
        serde_json::from_str(&serde_json::to_string(&reference)?)?
    );
    assert!(!format!("{reference:?}").contains("example.test"));
    Ok(())
}

#[test]
fn evidence_uses_url_only_and_preserves_old_signed_commands()
-> Result<(), Box<dyn std::error::Error>> {
    let url = "https://example.test/delivery";
    let reference = EvidenceReference::new(url.to_owned())?;
    assert_eq!(
        serde_json::to_value(&reference)?,
        serde_json::json!({"url":url})
    );
    for hash in ["", "no longer required"] {
        assert_eq!(
            serde_json::from_value::<EvidenceReference>(
                serde_json::json!({"url":url,"sha256":hash})
            )?,
            reference
        );
    }
    // Preserve signed bytes and command equality for operations queued before this change.
    let hash = PayloadHash::from_bytes([7; 32]);
    let old_json =
        serde_json::from_value::<EvidenceReference>(serde_json::json!({"url":url,"sha256":hash}))?;
    let old_bytes = (url.to_owned(), hash).encode();
    let restored = EvidenceReference::decode(&mut old_bytes.as_slice())?;
    assert_eq!(restored, old_json);
    assert_eq!(restored.encode(), old_bytes);
    let restored_json = serde_json::to_value(&restored)?;
    assert_eq!(restored_json, serde_json::json!({"url":url,"sha256":hash}));
    let reloaded: EvidenceReference = serde_json::from_value(restored_json)?;
    assert_eq!(reloaded.encode(), old_bytes);
    assert!(
        serde_json::from_value::<EvidenceReference>(
            serde_json::json!({"url":url,"author":"untrusted"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn current_evidence_scale_is_explicit_and_public_json_stays_compatible()
-> Result<(), Box<dyn std::error::Error>> {
    let original = EvidenceReference::new("https://example.test/delivery".into())?;
    let legacy = EvidenceRecordReferenceV1::Url(original.clone());
    assert_eq!(legacy.encode()[0], 0);
    assert_eq!(&legacy.encode()[1..], &original.encode());
    assert_eq!(
        legacy,
        EvidenceRecordReferenceV1::decode(&mut &legacy.encode()[..])?
    );
    assert_eq!(
        serde_json::to_value(&legacy)?,
        serde_json::to_value(&original)?
    );
    let committed = EvidenceRecordReferenceV1::Committed(EvidenceCommitmentV1 {
        record_id: EntityId::from_bytes([9; 16]),
        hash: PayloadHash::from_bytes([7; 32]),
    });
    let bytes = committed.encode();
    assert_eq!(bytes.len(), 49);
    assert_eq!(bytes[0], 1);
    assert_eq!(
        committed,
        EvidenceRecordReferenceV1::decode(&mut &bytes[..])?
    );
    assert!(EvidenceReference::decode(&mut &bytes[..]).is_err());
    assert!(committed.url().is_none());
    for value in [
        serde_json::json!({"url":"https://example.test","hash":PayloadHash::from_bytes([7;32])}),
        serde_json::json!({"recordId":EntityId::from_bytes([9;16]),"hash":PayloadHash::from_bytes([7;32]),"url":"https://example.test"}),
    ] {
        assert!(serde_json::from_value::<EvidenceRecordReferenceV1>(value).is_err());
    }
    assert!(EvidenceRecordReferenceV1::decode(&mut &[0xff, 2][..]).is_err());
    assert!(EvidenceRecordReferenceV1::decode(&mut &[0xfd, 0xff][..]).is_err());
    assert!(EvidenceRecordReferenceV1::decode(&mut &bytes[..48]).is_err());
    Ok(())
}

#[test]
fn a_dispute_reads_the_contracts_status_with_its_decision() -> Result<(), Box<dyn std::error::Error>>
{
    let account = AccountId32::from_bytes([5; 32]);
    let mut dispute = Dispute {
        dispute_id: EntityId::from_bytes([1; 16]),
        project_id: EntityId::from_bytes([2; 16]),
        milestone_id: EntityId::from_bytes([3; 16]),
        rejected_submission_id: EntityId::from_bytes([4; 16]),
        status: DisputeStatus::Open,
        opened_by: account,
        counterparty: account,
        opened_at: UnixSeconds::new(7),
        evidence: None,
        opening_comment_id: None,
        response: None,
        proposal_revision: 1,
        context_event_cursor: 2,
        resolution: None,
        decider: DisputeDecider::Operator,
        claims: Vec::new(),
    };
    // The contract's status follows the four IDs: index 0 alone when open.
    let open = dispute.encode();
    assert_eq!(open[64], 0);
    assert_eq!(Dispute::decode(&mut open.as_slice())?, dispute);
    assert_eq!(
        serde_json::to_value(&dispute)?["resolution"],
        serde_json::Value::Null
    );
    dispute.status = DisputeStatus::Resolved;
    dispute.resolution = Some(DisputeResolution {
        worker_percent: 40,
        decided_at: UnixSeconds::new(9),
        decided_by: account,
    });
    let resolved = dispute.encode();
    assert_eq!(resolved.len(), open.len() + 1 + 8 + 32);
    assert_eq!(&resolved[64..66], &[1, 40]);
    assert_eq!(Dispute::decode(&mut resolved.as_slice())?, dispute);
    let json = serde_json::to_value(&dispute)?;
    assert_eq!(json["status"], "Resolved");
    assert_eq!(json["resolution"]["workerPercent"], 40);
    Ok(())
}

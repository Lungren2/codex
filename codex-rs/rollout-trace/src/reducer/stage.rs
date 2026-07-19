use anyhow::Result;
use anyhow::bail;

use crate::model::StageResult;
use crate::model::StageStatus;

use super::TraceReducer;

impl TraceReducer {
    pub(super) fn reserve_stage(&mut self, stage: StageResult) -> Result<()> {
        stage.validate_bounds()?;
        if stage.status != StageStatus::Reserved {
            bail!("stage reservation {} is not reserved", stage.invocation_id);
        }
        if stage.attempt == 0 {
            bail!("stage reservation {} has attempt zero", stage.invocation_id);
        }
        if stage.run_id.as_str() != self.rollout.rollout_id.as_str() {
            bail!(
                "stage reservation {} has a foreign run id",
                stage.invocation_id
            );
        }
        if stage.deadline_at < stage.reserved_at {
            bail!(
                "stage reservation {} has a deadline before reservation",
                stage.invocation_id
            );
        }
        if stage.started_at.is_some() || stage.finished_at.is_some() || stage.error.is_some() {
            bail!(
                "stage reservation {} contains terminal fields",
                stage.invocation_id
            );
        }
        if self.rollout.stages.contains_key(&stage.invocation_id) {
            bail!("duplicate stage invocation {}", stage.invocation_id);
        }
        if let Some(parent_id) = &stage.parent_invocation_id
            && !self.rollout.stages.contains_key(parent_id)
        {
            bail!(
                "stage reservation {} has an unknown parent {parent_id}",
                stage.invocation_id
            );
        }
        for evidence_ref in &stage.evidence_refs {
            if !self
                .rollout
                .raw_payloads
                .contains_key(evidence_ref.as_str())
            {
                bail!(
                    "stage reservation {} has an unknown evidence ref {evidence_ref}",
                    stage.invocation_id
                );
            }
        }
        if let Some(previous) = self
            .rollout
            .stages
            .values()
            .filter(|previous| {
                previous.run_id == stage.run_id && previous.stage_id == stage.stage_id
            })
            .max_by_key(|previous| previous.attempt)
            && stage.attempt <= previous.attempt
        {
            bail!(
                "stage reservation {} has non-monotonic attempt {}",
                stage.invocation_id,
                stage.attempt
            );
        }

        let Some(code_cell) = self.rollout.code_cells.get_mut(stage.code_cell_id.as_str()) else {
            bail!(
                "stage reservation {} has an unknown code cell {}",
                stage.invocation_id,
                stage.code_cell_id
            );
        };
        code_cell
            .stage_invocation_ids
            .push(stage.invocation_id.clone());
        self.rollout
            .stages
            .insert(stage.invocation_id.clone(), stage);
        Ok(())
    }

    pub(super) fn finish_stage(&mut self, stage: StageResult) -> Result<()> {
        stage.validate_bounds()?;
        if !stage.status.is_terminal() {
            bail!(
                "stage terminal result {} is not terminal",
                stage.invocation_id
            );
        }
        let Some(reservation) = self.rollout.stages.get(&stage.invocation_id) else {
            bail!(
                "stage terminal result {} has no reservation",
                stage.invocation_id
            );
        };
        if reservation.status.is_terminal() {
            bail!(
                "stage invocation {} already has a terminal result",
                stage.invocation_id
            );
        }
        if reservation.run_id != stage.run_id
            || reservation.stage_id != stage.stage_id
            || reservation.invocation_id != stage.invocation_id
            || reservation.parent_invocation_id != stage.parent_invocation_id
            || reservation.code_cell_id != stage.code_cell_id
            || reservation.attempt != stage.attempt
            || reservation.reserved_at != stage.reserved_at
            || reservation.deadline_at != stage.deadline_at
            || reservation.effective_settings != stage.effective_settings
            || reservation.evidence_refs != stage.evidence_refs
        {
            bail!(
                "stage terminal result {} changed reservation fields",
                stage.invocation_id
            );
        }
        let (Some(started_at), Some(finished_at)) = (stage.started_at, stage.finished_at) else {
            bail!(
                "stage terminal result {} is missing timestamps",
                stage.invocation_id
            );
        };
        if started_at < stage.reserved_at || finished_at < started_at {
            bail!(
                "stage terminal result {} has invalid timestamps",
                stage.invocation_id
            );
        }

        self.rollout
            .stages
            .insert(stage.invocation_id.clone(), stage);
        Ok(())
    }
}

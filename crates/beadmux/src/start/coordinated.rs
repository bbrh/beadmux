//! The preview and the start of a coordinated run (ARCHITECTURE 8.49). The
//! checks without I/O are in [`beadmux_core::start::coordinated`].

use std::collections::BTreeMap;

use anyhow::Context as _;
use beadmux_beads::{Bead, bd_actor};
use beadmux_core::agent::launch::check_validation;
use beadmux_core::agent::root_lock::check_operator;
use beadmux_core::delegate::deliver::{ProposalStore, authorize, prepare, publish_hooks};
use beadmux_core::delegate::{RunAgent, RunMode, RunRecord, RunStore, StepCaller, handoff};
use beadmux_core::engine::bead::Evidence;
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::routing::Profile;
use beadmux_core::runtime::Runtime;
use beadmux_core::start::coordinated::{
    CoordinatedPreview, CoordinatedRequest, DeliverFacts, Facts, START_RUN, check, check_enabled,
    check_permitted,
};
use beadmux_core::worktree::base_branch;
use chrono::Utc;

use super::Starter;
use crate::context::AgentCli;
use crate::delegate::{Delegation, WorkerChecks};

impl Starter<'_> {
    pub(super) async fn preview_coordinated(
        &self,
        request: &CoordinatedRequest,
    ) -> anyhow::Result<CoordinatedPreview> {
        let (runtime, caller) = self.host()?;
        self.delegation(runtime).preview(caller, request).await
    }

    pub(super) async fn start_coordinated(
        &self,
        plan: CoordinatedPreview,
    ) -> anyhow::Result<RunRecord> {
        let (runtime, caller) = self.host()?;
        self.delegation(runtime).start(caller, plan).await
    }

    fn delegation<'b>(&'b self, runtime: &'b Runtime) -> Delegation<'b> {
        let options = runtime.options();
        Delegation {
            config: self.env.config,
            paths: runtime.paths(),
            workspace: &options.workspace,
            project_root: &options.project_root,
            beads: self.beads,
            runtime: Some(runtime),
            // The starter knows its caller already.
            caller: None,
        }
    }
}

impl Delegation<'_> {
    /// Checks the start request `request` ([`check`]), and then the
    /// agent CLIs of the coordinator and of the workers. The function
    /// starts nothing and writes nothing.
    async fn preview(
        &self,
        caller: &StepCaller,
        request: &CoordinatedRequest,
    ) -> anyhow::Result<CoordinatedPreview> {
        let runtime = self.require_runtime()?;
        if *caller == StepCaller::Operator {
            check_operator(self.project_root, None, START_RUN).await?;
        }
        let store = self.store();
        let open = store.open_run_async().await?;
        let beads = self
            .beads
            .list_all()
            .await
            .context("cannot read the beads")?;
        let deliver = if request.mode == RunMode::Deliver {
            // Nothing reads the source or the remote for another caller.
            check_permitted(self.config, caller, open.as_ref()).map_err(anyhow::Error::msg)?;
            Some(self.deliver_facts(&store, &beads, request).await?)
        } else {
            None
        };
        let refused_profiles = if request.route_workers {
            // No agent CLI starts for another caller.
            check_permitted(self.config, caller, open.as_ref()).map_err(anyhow::Error::msg)?;
            self.refused_profiles(runtime).await?
        } else {
            BTreeMap::new()
        };
        let claimant = bd_actor(self.project_root).await;
        let known_agent = |id: &str| runtime.agents().get(id).is_some();
        let facts = Facts {
            config: self.config,
            project_root: self.project_root,
            beads: &beads,
            open_run: open.as_ref(),
            caller,
            claimant: &claimant,
            known_agent: &known_agent,
            deliver: deliver.as_ref(),
            refused_profiles: &refused_profiles,
        };
        let plan = check(&facts, request)?;
        // The approval has the checks of the workers of a routed run.
        let has_fixed_worker = plan.new.mode == RunMode::Implement && plan.new.routing.is_none();
        let worker = has_fixed_worker.then_some(&plan.new.worker);
        self.check_agents(runtime, Some(&plan.new.coordinator), worker)
            .await?;
        if let Some(deliver) = &deliver {
            self.check_reviewer(runtime, &plan.new.worker, !deliver.checks.is_empty())
                .await?;
        }
        Ok(plan)
    }

    /// The profiles of the lists that cannot start a worker now, with the
    /// reason.
    async fn refused_profiles(
        &self,
        runtime: &Runtime,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let routing = &self.config.routing;
        let names = routing.listed().into_iter();
        // The approval gives the reason for a name without a valid definition.
        let profiles: Vec<(&str, &Profile)> = names
            .filter_map(|name| Some((name, routing.resolve(name).ok()?)))
            .collect();
        let ids = profiles.iter().map(|(_, profile)| profile.agent.as_str());
        let checks = WorkerChecks::load(self.config, self.paths, runtime, ids.collect()).await?;
        let refused = profiles.into_iter().filter_map(|(name, profile)| {
            let reason = checks.refusal(profile)?;
            Some((name.to_owned(), reason))
        });
        Ok(refused.collect())
    }

    /// Checks that the agent of the review sessions, and of the validation
    /// sessions when the project `has_checks`, can run.
    async fn check_reviewer(
        &self,
        runtime: &Runtime,
        agent: &RunAgent,
        has_checks: bool,
    ) -> anyhow::Result<()> {
        let id = agent.agent.as_deref();
        let id = id.unwrap_or(&self.config.agent.default);
        let def = runtime.agents().get(id);
        let checked = AgentCli::of(self.config, runtime.agents(), id)
            .with_context(|| format!("no agent definition has the id {id}"))?
            .check_start()
            .await;
        checked
            .map_err(anyhow::Error::msg)
            .context("a reviewer cannot start")?;
        if let Some(def) = def.filter(|_| has_checks) {
            let sandbox = self.config.agent.sandbox;
            check_validation(def, &self.config.agent_config(id), sandbox)
                .context("the checks cannot run with the agent of the reviews")?;
        }
        Ok(())
    }

    /// The facts for the start of the deliver run of `request`. It writes
    /// nothing and makes no remote call.
    pub(crate) async fn deliver_facts(
        &self,
        store: &RunStore,
        beads: &[Bead],
        request: &CoordinatedRequest,
    ) -> anyhow::Result<DeliverFacts> {
        let source = match request.source.as_deref().map(str::trim) {
            Some(id) => store.load_async(id).await?,
            None => {
                let mut runs = store.list_async().await?.into_iter();
                runs.find(|run| run.mode == RunMode::Implement).context(
                    "this project has no implement run. A deliver run needs the verified beads of \
                     an implement run that ended. Start one with `bdm delegate implement`",
                )?
            }
        };
        let runner = SystemRunner::default();
        // The rule of `Runtime::base_branch`.
        let setting = self.config.agent.base_branch.as_deref();
        let base = base_branch(self.project_root, request.base.as_deref().or(setting)).await?;
        let mut proposal = prepare(&runner, &source, &request.beads, beads, &base).await?;
        let mut hooks = Vec::new();
        if let Some(publish) = &request.publish {
            let (root, remote) = (self.project_root, publish.remote.trim());
            let authority = authorize(&runner, root, remote, publish.target.trim()).await?;
            proposal.authority = Some(authority);
            hooks = publish_hooks(&runner, root).await?;
        }
        let is_unrecorded = |id: &str| {
            let entry = source.beads.get(id);
            entry.is_some_and(|entry| entry.evidence() == Evidence::NotRecorded)
        };
        let ids = proposal.beads.iter().map(|bead| bead.bead.clone());
        Ok(DeliverFacts {
            unrecorded: ids.filter(|id| is_unrecorded(id)).collect(),
            source: source.id,
            proposal,
            checks: self.checks(),
            hooks,
        })
    }

    /// Starts the run of `plan`: makes the run record and the brief file,
    /// and starts the coordinator as a project session. When the coordinator does not start, the run ends at once
    /// with a note, so the project has no run without a coordinator.
    async fn start(
        &self,
        caller: &StepCaller,
        plan: CoordinatedPreview,
    ) -> anyhow::Result<RunRecord> {
        // The preview can be old.
        check_enabled(self.config).map_err(anyhow::Error::msg)?;
        caller.check_operator(START_RUN)?;
        check_operator(self.project_root, None, START_RUN).await?;
        let store = self.store();
        let now = Utc::now();
        // The store refuses a second run that is not ended.
        let run = store.create_async(plan.new, now).await?;
        let host = self.host(plan.size);
        let started = async {
            if let Some(proposal) = plan.proposal {
                let proposals = ProposalStore::new(&store);
                proposals.create_async(&run, proposal, now).await?;
            }
            let steps = self.steps(&store, &host, caller);
            steps.start_coordinator(&run.id).await
        };
        match started.await {
            Ok(run) => Ok(run),
            Err(error) => {
                let note = Some(error.to_string());
                if let Err(end) = handoff(&store, caller, &run.id, note, Utc::now()).await {
                    tracing::warn!(run = run.id, %end, "cannot end a run without a coordinator");
                }
                let text = format!("the delegated run {} did not start", run.id);
                Err(anyhow::Error::from(error).context(text))
            }
        }
    }
}

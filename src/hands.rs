//! What really changes this computer in an [operation](crate::operate).

use std::cell::{Cell, RefCell};
use std::path::Path;

use crate::disk::clean;
use crate::docker::{Container, Docker};
use crate::error::{Error, ErrorCode, quoted};
use crate::look::{Here, Progress};
use crate::measure;
use crate::model::{ContainerTask, MAX_STEPS, Millis, Refused, RunId, Task, Wish, is_id_of};
use crate::operate::{After, Ask, Found, Hands, Ready, Tell};
use crate::snapshots::Disks;
use crate::tools::Brew;
use crate::worktrees::{remove, restore, save};

/// What Docker does if the container says nothing about it.
const PATIENCE_S: i64 = 10;
/// However long a container wants, somebody waits for it.
const MAX_PATIENCE_S: i64 = 600;

pub struct System<'a> {
    home: Option<&'a Path>,
    /// The state folder.
    root: &'a Path,
    pub disks: Disks,
    pub brew: Brew,
    /// A test can look at a worktree as somebody will in a few days.
    pub clock: fn() -> Millis,
    /// What the last check found. The step that follows changes only that.
    held: RefCell<Option<Held>>,
    /// Whether the last step deleted the folder of a worktree, also if the rest went wrong.
    is_folder_gone: Cell<bool>,
}

enum Held {
    Folder(clean::Held),
    Worktree(remove::Held),
    Save(Box<save::Held>),
    Restore(Box<restore::Held>),
}

impl<'a> System<'a> {
    pub fn new(home: Option<&'a Path>, root: &'a Path) -> Self {
        Self {
            home,
            root,
            disks: Disks::default(),
            brew: Brew::default(),
            clock: measure::clock,
            held: RefCell::default(),
            is_folder_gone: Cell::default(),
        }
    }

    fn places(&self) -> clean::Places<'a> {
        clean::Places {
            home: self.home,
            root: self.root,
        }
    }

    fn here(&self) -> Here<'a> {
        Here {
            root: self.root,
            home: self.home,
            clock: self.clock,
            places: None,
        }
    }
}

impl Hands for System<'_> {
    fn find(&self, wish: &Wish, tell: &mut Ask<'_>) -> Result<Found, Error> {
        match wish {
            Wish::StopContainers { containers } => self.find_containers(containers),
            Wish::DeleteSnapshots { snapshots } => self.disks.find(snapshots),
            Wish::ThinSnapshots { bytes } => self.disks.find_room(*bytes),
            Wish::CleanFolders { paths } => clean::find(self.places(), paths, tell),
            Wish::RemoveWorktrees { worktrees, proof } => {
                remove::find(&self.here(), worktrees, *proof, tell)
            }
            Wish::SaveWorktree { worktree } => save::find(&self.here(), worktree, tell),
            Wish::RestoreWorktree { backup } => restore::find(&self.here(), backup, tell),
            Wish::UpdateTools { tools, is_all } => {
                self.brew.find_updates(&self.here(), tools, *is_all, tell)
            }
        }
    }

    fn check(&self, _: &RunId, task: &Task, tell: &mut Tell<'_>) -> Result<Ready, Error> {
        match task {
            Task::StopContainer(planned) => {
                let docker = self.docker(planned)?;
                let Some(container) = docker.container(&planned.id)? else {
                    return Err(outdated("this container is not there any more"));
                };
                let now = task_of(&docker, &container);
                if now != *planned {
                    return Err(outdated("this container was changed since it was planned"));
                }
                Ok(match container.is_running {
                    true => Ready::Yes,
                    false => Ready::Already,
                })
            }
            Task::DeleteSnapshot(planned) => self.disks.check_delete(planned),
            Task::ThinSnapshots(planned) => self.disks.check_thin(planned),
            Task::CleanFolder(planned) => {
                let held = clean::check(self.places(), planned, tell)?;
                Ok(self.hold(held.map(Held::Folder)))
            }
            Task::RemoveWorktree(planned) => {
                let held = remove::check(&self.here(), planned, tell)?;
                Ok(self.hold(held.map(Held::Worktree)))
            }
            Task::SaveWorktree(planned) => {
                let held = save::check(&self.here(), planned, tell)?;
                self.held.replace(Some(Held::Save(Box::new(held))));
                Ok(Ready::Yes)
            }
            Task::RestoreWorktree(planned) => {
                let held = restore::check(&self.here(), planned, tell)?;
                self.held.replace(Some(Held::Restore(Box::new(held))));
                Ok(Ready::Yes)
            }
            Task::UpdateTool(planned) => self.brew.check_update(planned, self.home, tell),
        }
    }

    fn carry_out(
        &self,
        run: &RunId,
        task: &Task,
        tell: &mut Tell<'_>,
    ) -> Result<Option<String>, Error> {
        let mut beat = |name: &str| {
            tell(Progress {
                at: Some(name.to_owned()),
                ..Progress::default()
            });
        };
        self.is_folder_gone.set(false);
        match task {
            Task::StopContainer(planned) => {
                let docker = self.docker(planned)?;
                docker.stop(&planned.id, planned.patience_s, &mut || beat(&planned.name))?;
                Ok(None)
            }
            Task::DeleteSnapshot(planned) => {
                self.disks.delete(planned, &mut || beat(&planned.name))?;
                Ok(None)
            }
            Task::ThinSnapshots(planned) => {
                let at = &planned.volume.mount_point;
                self.disks.thin(planned, &mut || beat(at)).map(Some)
            }
            Task::CleanFolder(_) => match self.held.take() {
                Some(Held::Folder(held)) => clean::remove(held, tell).map(|()| None),
                _ => Err(outdated("nobody looked at this folder first")),
            },
            Task::RemoveWorktree(planned) => match self.held.take() {
                Some(Held::Worktree(held)) => {
                    let is_gone = &self.is_folder_gone;
                    remove::remove(&self.here(), held, planned, is_gone, tell).map(|()| None)
                }
                _ => Err(outdated("nobody looked at this worktree first")),
            },
            Task::SaveWorktree(planned) => match self.held.take() {
                Some(Held::Save(held)) => save::save(&self.here(), *held, run, planned, tell),
                _ => Err(outdated("nobody looked at this worktree first")),
            },
            Task::RestoreWorktree(_) => match self.held.take() {
                Some(Held::Restore(held)) => restore::restore(*held, tell).map(|()| None),
                _ => Err(outdated("nobody looked at this worktree first")),
            },
            Task::UpdateTool(planned) => {
                let name = planned.formula.as_str();
                self.brew.update(planned, self.home, &mut || beat(name))
            }
        }
    }

    fn is_done(&self, run: &RunId, task: &Task, ended_well: bool) -> Result<After, Error> {
        match task {
            Task::StopContainer(planned) => {
                let container = self.docker(planned)?.container(&planned.id)?;
                Ok(container.is_none_or(|one| !one.is_running).into())
            }
            Task::DeleteSnapshot(planned) => self.disks.is_deleted(planned).map(After::from),
            Task::ThinSnapshots(planned) => self.disks.is_thinned(planned, ended_well),
            Task::CleanFolder(planned) => clean::is_gone(planned, ended_well).map(After::from),
            Task::RemoveWorktree(planned) => remove::is_done(planned, self.is_folder_gone.take()),
            Task::SaveWorktree(planned) => save::is_saved(run, planned),
            Task::RestoreWorktree(planned) => restore::is_restored(planned).map(After::from),
            Task::UpdateTool(planned) => self.brew.is_updated(planned, self.home, ended_well),
        }
    }
}

impl System<'_> {
    /// Keeps it for the step that follows. `None` if there is nothing left to do.
    fn hold(&self, held: Option<Held>) -> Ready {
        let ready = held.as_ref().map_or(Ready::Already, |_| Ready::Yes);
        self.held.replace(held);
        ready
    }

    /// Only the Docker of the plan.
    fn docker(&self, planned: &ContainerTask) -> Result<Docker, Error> {
        let docker = Docker::find(self.home)?;
        if docker.endpoint == planned.endpoint && docker.engine == planned.engine {
            return Ok(docker);
        }
        Err(outdated(
            "docker uses another Docker now than when this was planned",
        ))
    }

    fn find_containers(&self, wanted: &[String]) -> Result<Found, Error> {
        if !(1..=MAX_STEPS).contains(&wanted.len()) {
            let message = format!("name at least one container, and at most {MAX_STEPS}");
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let docker = Docker::find(self.home)?;
        let all = docker.containers()?;
        let (mut found, mut seen) = (Found::default(), Vec::new());
        for what in wanted {
            match pick(&all, what) {
                Ok(container) if seen.contains(&&container.id) => {}
                Ok(container) => {
                    seen.push(&container.id);
                    let task = task_of(&docker, container);
                    found.steps.push(Task::StopContainer(task));
                }
                Err(error) => found.refused.push(Refused {
                    what: what.clone(),
                    error,
                }),
            }
        }
        Ok(found)
    }
}

pub(crate) fn outdated(message: &str) -> Error {
    Error::new(ErrorCode::OutdatedPlan, message)
}

fn task_of(docker: &Docker, container: &Container) -> ContainerTask {
    let patience = match container.patience_s.unwrap_or(PATIENCE_S) {
        ..0 => MAX_PATIENCE_S,
        seconds => seconds.min(MAX_PATIENCE_S),
    };
    ContainerTask {
        endpoint: docker.endpoint.clone(),
        engine: docker.engine.clone(),
        id: container.id.clone(),
        name: container.name.clone(),
        image: container.image.clone(),
        is_removed: container.is_removed,
        restart: container.restart.clone(),
        patience_s: patience as u32,
    }
}

/// The only container with this name, or with an ID that starts like this.
fn pick<'a>(all: &'a [Container], what: &str) -> Result<&'a Container, Error> {
    let mut fitting = all
        .iter()
        .filter(|one| one.name == what || is_id_of(what, &one.id));
    let refuse = |code, message: String| Err(Error::new(code, message));
    match (fitting.next(), fitting.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => {
            let message = format!(
                "there is no container with the name {}; an ID needs at least 12 characters",
                quoted(what)
            );
            refuse(ErrorCode::InvalidValue, message)
        }
        (Some(one), Some(other)) => {
            let message = format!(
                "{} can be the container {} or {}",
                quoted(what),
                quoted(&one.name),
                quoted(&other.name)
            );
            refuse(ErrorCode::NameConflict, message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(id: &str, name: &str) -> Container {
        Container {
            id: id.repeat(16),
            name: name.into(),
            image: "example/web:1".into(),
            status: "running".into(),
            ports: Vec::new(),
            is_running: true,
            is_removed: false,
            restart: "no".into(),
            patience_s: None,
        }
    }

    #[test]
    fn a_container_is_only_picked_if_there_is_no_doubt() {
        let all = [
            container("abcd", "web"),
            container("abce", "abcdabcdabcd"),
            container("0123", "web-1"),
        ];
        let name = |what: &str| pick(&all, what).map(|one| &*one.name).map_err(|e| e.code);
        assert_eq!(name("web"), Ok("web"));
        assert_eq!(name(&"0123".repeat(16)), Ok("web-1"));
        assert_eq!(name("012301230123"), Ok("web-1"));
        assert_eq!(name("abcdabcdabcd"), Err(ErrorCode::NameConflict));
        for what in ["", "we", "01230123012", "0123012301239", "WEB", "/web"] {
            assert_eq!(name(what), Err(ErrorCode::InvalidValue), "{what}");
        }
    }

    #[test]
    fn a_container_gets_the_time_that_it_wants_with_an_end() {
        let docker = Docker::fake("unix:///run/docker.sock", "engine");
        for (wants, gets) in [
            (None, 10),
            (Some(0), 0),
            (Some(90), 90),
            (Some(-1), 600),
            (Some(i64::MAX), 600),
        ] {
            let mut one = container("abcd", "web");
            one.patience_s = wants;
            assert_eq!(task_of(&docker, &one).patience_s, gets);
        }
    }
}

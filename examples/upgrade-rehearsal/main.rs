//! Rehearses an upgrade and a rollback with the built programs of two releases.
//!
//! `scripts/upgrade-rehearsal.sh` builds both, prepares PostgreSQL and starts this. Three services keep
//! their directories, databases and configuration files while their programs change one after the other:
//! the old release writes the state, the new one takes it over, and the old one takes it back. In
//! between every pair of neighbours has run with both combinations of releases. The first expectation
//! that is not met ends the rehearsal with a panic.
//!
//! No test, because it needs the source of another release. Nothing here contacts another machine.
#![cfg_attr(not(unix), allow(dead_code))]

mod deployment;
mod ledger;
mod outside;
mod plan;
mod service;

use deployment::Deployment;
use service::Release;
use std::path::Path;

#[tokio::main]
async fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [old, old_source, new, new_source, directory, postgres, sdk] = &arguments[..] else {
        panic!("start scripts/upgrade-rehearsal.sh instead, which knows the arguments");
    };
    let release = |name, program: &String, source: &String| Release {
        name,
        program: program.into(),
        protocol: Path::new(source).join("protocol"),
    };
    let old = release("old", old, old_source);
    let new = release("new", new, new_source);
    let port = |text: &String| text.parse().unwrap();
    let mut deployment = Deployment::prepare(Path::new(directory), port(postgres), port(sdk)).await;
    rehearse(&mut deployment, &old, &new).await;
    println!("The rehearsal has passed.");
}

async fn rehearse(it: &mut Deployment, old: &Release, new: &Release) {
    it.step("The old release builds the state");
    it.publisher.start(old).await;
    it.registry.start(old).await;
    it.consumer.start(old).await;
    it.has_published(1).await;
    it.serves().await;
    it.fills_the_ledger().await;

    it.step("The new publisher takes the state over; registry and consumer are old");
    it.outside.announce_master(2);
    it.replace_publisher(old, new, new).await;
    it.replaces_what_nobody_has_accepted().await;
    it.supersedes_an_accepted_job().await;
    it.has_published(2).await;
    it.serves().await;

    it.step("The new registry between a new publisher and an old consumer");
    it.registry.stop().await;
    it.registry.start(new).await;
    it.outside.announce_master(3);
    it.has_published(3).await;

    it.step("Everything is new");
    it.consumer.stop().await;
    it.consumer.start(new).await;
    it.has_published(3).await;
    it.leaves_a_job_with_the_updater().await;
    it.serves().await;

    it.step("Back to the old publisher; registry and consumer are new");
    it.outside.announce_master(4);
    it.replace_publisher(old, new, old).await;
    it.old_release_goes_on_with_the_ledger().await;
    it.has_published(4).await;
    it.serves().await;

    it.step("The old registry between an old publisher and a new consumer");
    it.registry.stop().await;
    it.registry.start(old).await;
    it.outside.announce_master(5);
    it.has_published(5).await;

    it.step("Everything is old again");
    it.consumer.stop().await;
    it.consumer.start(old).await;
    it.has_published(5).await;
    it.serves().await;
    it.repeated_nothing();

    it.step("The new release with every new setting, and the old one without them");
    it.publisher.stop().await;
    it.registry.stop().await;
    it.new_settings_work(new).await;
    it.old_release_refuses_new_settings(old).await;
    it.registry.start(old).await;
    it.publisher.start(old).await;
    it.has_published(5).await;
    it.serves().await;
    it.repeated_nothing();

    it.registry.stop().await;
    it.publisher.stop().await;
    it.consumer.stop().await;
    it.logged_no_error();
}

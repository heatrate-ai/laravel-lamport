//! `race`: students after a course's last seats, over HTTP.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use laravel::console::{Console, command};
use laravel::http::client::{self, Error};
use laravel::stream::{self, StreamExt};
use serde_json::json;

use crate::workbench::auth::token;

/// How many students ask at once: each takes an open file, and macOS gives a terminal 256.
const AT_ONCE: usize = 200;

/// Send students after a course's last seats, all at once, and check that exactly as many get in.
#[command("race")]
pub async fn race(
    /// How many students subscribe; past 200, each waits for another's answer.
    #[arg(long, default_value_t = 200, value_parser = laravel::console::clap::value_parser!(u32).range(1..))]
    students: u32,
    /// How many seats the course has.
    #[arg(long, default_value_t = 10, value_parser = laravel::console::clap::value_parser!(u32).range(1..))]
    seats: u32,
    /// The running workbench's address.
    #[arg(long, default_value = "http://127.0.0.1:8000")]
    url: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    // A course of its own, so a race can follow another.
    let course = format!("race-{}", laravel::now().timestamp().as_microsecond());
    let defined = client::post(format!("{url}/api/courses"))
        .json(json!({ "course": course, "capacity": seats }))
        .await;
    match defined {
        Ok(response) => response.ensure_successful()?,
        Err(Error::Connection(_)) => {
            console.error(format!(
                "No workbench answers at {url}. Start it with `cargo workbench start`."
            ));
            return Ok(1);
        }
        Err(error) => return Err(error.into()),
    };

    console.info(format!("{students} students race for {seats} seats of `{course}`..."));
    let subscriptions = format!("{url}/api/courses/{course}/subscriptions");
    let answers: Vec<_> = stream::iter(0..students)
        .map(|student| subscribe(&subscriptions, student, seats))
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;

    let mut statuses = BTreeMap::<u16, u32>::new();
    let mut conflicts = 0;
    let mut slowest = Duration::ZERO;
    for answer in answers {
        let (status, met, took) = answer?;
        *statuses.entry(status).or_default() += 1;
        conflicts += met;
        slowest = slowest.max(took);
    }
    console.table(
        ["Status", "Students"],
        statuses
            .iter()
            .map(|(status, count)| [status.to_string(), count.to_string()]),
    );

    let admitted = statuses.get(&201).copied().unwrap_or_default();
    let verdict =
        format!("{admitted} of {students} students got one of the {seats} seats, after {conflicts} conflicts");
    let answered = statuses.keys().all(|status| matches!(status, 201 | 422));
    console.info(format!("The slowest answer took {} ms.", slowest.as_millis()));
    if admitted == seats.min(students) && answered {
        console.success(format!("{verdict}."));
        Ok(0)
    } else {
        console.error(format!("{verdict}: the race went wrong."));
        Ok(1)
    }
}

/// Subscribes a student, asking again after a conflict, and returns the answer's status, how
/// many conflicts came before it, and how long the slowest of the student's answers took.
///
/// A student conflicts only when another subscribes, so there are no more conflicts to meet than
/// seats.
async fn subscribe(url: &str, student: u32, seats: u32) -> Result<(u16, u32, Duration), Error> {
    let mut conflicts = 0;
    let mut slowest = Duration::ZERO;
    loop {
        let asked = Instant::now();
        let answer = client::post(url).token(token(&format!("student-{student}"))).await?;
        slowest = slowest.max(asked.elapsed());
        let status = answer.status().as_u16();
        if status != 409 || conflicts == seats {
            return Ok((status, conflicts, slowest));
        }
        conflicts += 1;
    }
}

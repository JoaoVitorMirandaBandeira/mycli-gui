//! Ao fechar a janela, as consultas em andamento são canceladas no servidor (`KILL QUERY`): sem
//! isso o MySQL continuaria executando (e segurando locks) depois que o app saiu (#76).
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Quanto o fechamento espera, no total, pelos `KILL QUERY`. A janela não pode travar com o
/// servidor fora do ar; passado o prazo o app sai e o servidor se vira com a conexão caída.
pub const KILL_DEADLINE: Duration = Duration::from_millis(1500);

/// Roda cada tarefa na sua thread, em paralelo, e espera até `deadline` no total. Devolve
/// quantas terminaram a tempo. As que passarem do prazo seguem em segundo plano e morrem com o
/// processo.
pub fn run_bounded(jobs: Vec<Box<dyn FnOnce() + Send>>, deadline: Duration) -> usize {
    let total = jobs.len();
    let (tx, rx) = mpsc::channel();
    for job in jobs {
        let tx = tx.clone();
        std::thread::spawn(move || {
            job();
            _ = tx.send(());
        });
    }
    drop(tx);
    let end = Instant::now() + deadline;
    let mut done = 0;
    while done < total {
        let left = end.saturating_duration_since(Instant::now());
        if rx.recv_timeout(left).is_err() {
            break;
        }
        done += 1;
    }
    done
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn runs_every_job_and_returns_when_all_finish() {
        let count = Arc::new(AtomicUsize::new(0));
        let jobs: Vec<Box<dyn FnOnce() + Send>> = (0..3)
            .map(|_| {
                let c = count.clone();
                Box::new(move || _ = c.fetch_add(1, Ordering::SeqCst)) as Box<dyn FnOnce() + Send>
            })
            .collect();
        assert_eq!(run_bounded(jobs, Duration::from_secs(5)), 3);
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn no_jobs_returns_immediately() {
        assert_eq!(run_bounded(Vec::new(), Duration::from_secs(5)), 0);
    }

    #[test]
    fn a_stuck_job_does_not_hold_the_window_past_the_deadline() {
        let jobs: Vec<Box<dyn FnOnce() + Send>> =
            vec![Box::new(|| std::thread::sleep(Duration::from_secs(10))), Box::new(|| {})];
        let started = Instant::now();
        assert_eq!(run_bounded(jobs, Duration::from_millis(200)), 1);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

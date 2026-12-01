use crate::logger::{LogState, Move};
use std::{borrow::Cow, collections::VecDeque, io::Result, path::PathBuf};
use tokio::{fs, io::AsyncWriteExt};

pub struct History {
    pub path: PathBuf,
    pub values: VecDeque<Cow<'static, str>>,
    pub pos: usize,
    pub max: usize,
}
impl History {
    pub async fn new(path: PathBuf, max: usize) -> Self {
        let file_path = path.join("history.txt");
        let values = if let Ok(true) = fs::try_exists(&file_path).await {
            fs::read_to_string(file_path).await.map_or_else(
                |err| {
                    log::warn!("Failed to load history: {err}");
                    VecDeque::new()
                },
                |history| {
                    history
                        .lines()
                        .filter(|line| !line.is_empty())
                        .map(|line| Cow::Owned(line.to_string()))
                        .rev()
                        .take(max)
                        .collect()
                },
            )
        } else {
            VecDeque::new()
        };
        History {
            path,
            values,
            pos: 0,
            max,
        }
    }
}
impl History {
    pub fn push(&mut self, out: String) {
        if out.is_empty() || (!self.values.is_empty() && self.values[0] == out) {
            return;
        }
        self.values.push_front(Cow::Owned(out));
        if self.values.len() > self.max {
            self.values.truncate(self.max);
        }
    }
    pub fn update(state: &mut LogState, dir: Move) -> Result<()> {
        if state.history.values.is_empty() {
            return Ok(());
        }
        let len = state.history.values.len();
        match dir {
            Move::Up => state.history.pos = (state.history.pos + 1) % (len + 1),
            Move::Down if state.history.pos != 0 => state.history.pos -= 1,
            _ => (),
        }
        if state.history.pos == 0 {
            state.reset()?;
            return Ok(());
        }
        let text = state.history.values[state.history.pos - 1].clone();
        state.out.text = text.to_string();
        let length = text.chars().count();
        state.completion.update(&mut state.out, length);
        state.rewrite_input(length, length)?;
        Ok(())
    }
    pub async fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.path).await?;
        let path = self.path.join("history.txt");
        if let Ok(true) = fs::try_exists(&path).await {
            fs::remove_file(&path).await?;
        }
        let mut file = fs::File::create_new(&path).await?;
        for line in self.values.iter().rev() {
            file.write_all(format!("{line}\n").as_bytes()).await?;
        }
        file.flush().await?;
        file.set_len(file.metadata().await?.len().saturating_sub(1))
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!("steel_history_{label}_{}_{id}", process::id()))
    }

    #[tokio::test]
    async fn empty_history_file_does_not_create_phantom_entry() {
        let dir = unique_temp_dir("empty");
        fs::create_dir_all(&dir).await.expect("temp dir created");
        fs::write(dir.join("history.txt"), "")
            .await
            .expect("empty history written");

        let history = History::new(dir.clone(), 10).await;
        assert!(history.values.is_empty());

        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn push_deduplicates_consecutive_and_enforces_max_capacity() {
        let dir = unique_temp_dir("cap");
        let mut history = History::new(dir.clone(), 3).await;

        history.push(String::new());
        assert!(history.values.is_empty());

        history.push("say one".to_owned());
        history.push("say one".to_owned());
        history.push("say two".to_owned());
        history.push("say three".to_owned());
        history.push("say four".to_owned());

        let entries: Vec<&str> = history.values.iter().map(Cow::as_ref).collect();
        assert_eq!(entries, vec!["say four", "say three", "say two"]);

        history.save().await.expect("history saves");
        let reloaded = History::new(dir.clone(), 2).await;
        let reloaded_entries: Vec<&str> = reloaded.values.iter().map(Cow::as_ref).collect();
        assert_eq!(reloaded_entries, vec!["say four", "say three"]);

        let _ = fs::remove_dir_all(&dir).await;
    }
}

//! Saving a bank's sounds: the shown one, or all of them, as WAV or Ogg Opus.

use super::*;
use crate::sound::Format;
use batch_ui::write_file as write;
use std::path::PathBuf;

fn base_name(a: &Asset) -> &str {
    let base = a.name.rsplit('/').next().unwrap_or(&a.name);
    base.strip_suffix(".awc").unwrap_or(base)
}

impl Chomp {
    pub(super) fn export_sound(&mut self, format: Format, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let (id, index) = (s.id, s.index);
        let a = &lib.assets[id as usize];
        let file = format!("{}_{:08x}.{}", base_name(a), bank.sounds[index].id, format.extension());
        let a = a.clone();
        self.save_as(&a, file, cx, move |this, dest, cx| this.write_sound(bank, index, format, dest, cx));
    }

    fn write_sound(&mut self, bank: Arc<sound::Bank>, index: usize, format: Format, dest: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    let bytes = sound::export(&bank.bytes, &bank.sounds[index], format)?;
                    write(&out, &bytes)?;
                    Ok::<_, String>(bytes.len() as u64)
                })
                .await;
            this.update(cx, |this, cx| this.say_audio_saved(r, &dest, cx)).ok();
        })
        .detach();
    }

    /// The bank's tracks as one file.
    pub(super) fn export_channels(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let a = lib.assets[s.id as usize].clone();
        let file = format!("{}_all.wav", base_name(&a));
        self.save_as(&a, file, cx, move |_, dest, cx| {
            cx.spawn(async move |this, cx| {
                let out = dest.clone();
                let r = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = sound::export_channels(&bank.bytes, &bank.sounds)?;
                        write(&out, &bytes)?;
                        Ok::<_, String>(bytes.len() as u64)
                    })
                    .await;
                this.update(cx, |this, cx| this.say_audio_saved(r, &dest, cx)).ok();
            })
            .detach();
        });
    }

    pub(super) fn say_audio_saved(&mut self, r: Result<u64, String>, dest: &std::path::Path, cx: &mut Context<Self>) {
        let msg = match r {
            Ok(n) => trf("Audio saved · {} · {}", &[&human_size(n), &dest.display()]),
            Err(e) => trf("Audio export failed: {}", &[&e]),
        };
        self.say(msg, cx);
    }

    /// All the bank's sounds into a folder of their own.
    pub(super) fn export_bank(&mut self, format: Format, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(bank) = s.bank.clone() else { return };
        let a = lib.assets[s.id as usize].clone();
        // Not the bank's own name: Extract writes a file there.
        let name = format!("{}_{}", base_name(&a), format.extension());
        let batch = batch_ui::Batch {
            total: bank.sounds.len(),
            summary: "{} of {} sounds saved · {}",
            item: Box::new(move |i| {
                let s = &bank.sounds[i];
                // The position keeps repeated ids apart, in the bank's order.
                Ok((format!("{:04}_{:08x}.{}", i + 1, s.id, format.extension()), sound::export(&bank.bytes, s, format)?))
            }),
        };
        self.export_batch(&a, name, batch, cx);
    }
}

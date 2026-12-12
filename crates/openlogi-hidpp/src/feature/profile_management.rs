//! G512 X 75 file and live-tag protocol, reverse-engineered from G HUB 39.1.2.
//! Unlike 0x8100 sector reads, 0x8101 has a device-wide transfer cursor.
//! Serialize whole transfers on a device, including the final commit.

use crate::{
    feature::{FeatureEndpoint, onboard_profiles::OnboardMode},
    protocol::v20::Hidpp20Error,
};
use openlogi_hidpp_derive::Feature;
use std::num::NonZeroU8;

/// File storage and volatile live tags (0x8101).
#[derive(Feature)]
#[creatable(id = 0x8101, version = 0)]
pub struct ProfileManagementFeature {
    endpoint: FeatureEndpoint,
}

fn request(data: &[u8]) -> [u8; 16] {
    let mut args = [0; 16];
    args[..data.len()].copy_from_slice(data);
    args
}

fn tag_commit(feature: u16, tag: u8, len: u16, crc: u32) -> [u8; 16] {
    let mut args = request(&feature.to_be_bytes());
    args[2..5].copy_from_slice(&[tag, 2, 0]); // high byte of u24 length is zero (fn2 takes u16)
    args[5..7].copy_from_slice(&len.to_be_bytes());
    args[7..11].copy_from_slice(&crc.to_be_bytes());
    args
}

fn file_header(file: u16, len: u16) -> [u8; 16] {
    let mut args = request(&file.to_be_bytes());
    args[2..4].copy_from_slice(&len.to_be_bytes());
    args
}

impl ProfileManagementFeature {
    /// Change the volatile mode. The discriminants differ from 0x8100.
    async fn set_mode(&self, mode: OnboardMode) -> Result<(), Hidpp20Error> {
        let value = match mode {
            OnboardMode::Host => 5,
            OnboardMode::Onboard => 0,
        };
        self.endpoint
            .call_long_write_through(6, request(&[value]))
            .await?;
        Ok(())
    }

    /// Query the active slot without switching to onboard mode.
    pub async fn active_slot(&self) -> Result<Option<NonZeroU8>, Hidpp20Error> {
        Ok(NonZeroU8::new(
            self.endpoint
                .call_long(6, request(&[15]))
                .await?
                .extend_payload()[2],
        ))
    }

    async fn upload(&self, data: &[u8]) -> Result<u16, Hidpp20Error> {
        if data.is_empty() {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        let len = u16::try_from(data.len()).map_err(|_| Hidpp20Error::UnsupportedResponse)?;
        self.endpoint
            .call_long_write_through(2, request(&len.to_be_bytes()))
            .await?;
        // No capture establishes the fn3 counter layout or base. The reference
        // ignores it. On failure stop before commit and restart with fn2 on
        // the next upload. Retrying one block would advance the cursor twice.
        for (block, chunk) in data.chunks(16).enumerate() {
            self.endpoint
                .call_long_write_through(3, request(chunk))
                .await
                .inspect_err(|error| {
                    tracing::debug!(block, ?error, "profile transfer block failed");
                })?;
        }
        Ok(len)
    }

    /// Upload and activate a live tag without writing flash.
    #[tracing::instrument(level = "debug", skip(self, data), fields(profile = "0x8101"))]
    pub async fn write_tag(&self, feature: u16, tag: u8, data: &[u8]) -> Result<(), Hidpp20Error> {
        let len = self.upload(data).await?;
        self.endpoint
            .call_long_write_through(9, tag_commit(feature, tag, len, crc32fast::hash(data)))
            .await?;
        Ok(())
    }

    /// Read exactly the requested file length, discarding final block padding.
    ///
    /// The file selection drains its native write before the response
    /// deadline: a selection still on the wire after a timeout would redirect
    /// the next transfer's offset reads to this file. Callers must drive this
    /// future to completion, and finish the read before starting another
    /// transfer on the device.
    pub async fn read_file(&self, file: u16, len: u16) -> Result<Vec<u8>, Hidpp20Error> {
        self.endpoint
            .call_long_write_through(8, file_header(file, len))
            .await?;
        let mut data = Vec::with_capacity(len.into());
        for offset in (0..len).step_by(16) {
            let reply = self
                .endpoint
                .call_long(12, request(&offset.to_be_bytes()))
                .await?;
            if reply.payload_len() != 16 {
                return Err(Hidpp20Error::UnsupportedResponse);
            }
            data.extend_from_slice(&reply.extend_payload()[..usize::from((len - offset).min(16))]);
        }
        Ok(data)
    }

    /// Let the host set lighting and report rate. Host control is volatile.
    pub async fn enter_host_mode(&self) -> Result<(), Hidpp20Error> {
        self.set_mode(OnboardMode::Host).await
    }

    /// Hand control back to the stored profile.
    pub async fn enter_onboard_mode(&self) -> Result<(), Hidpp20Error> {
        self.set_mode(OnboardMode::Onboard).await
    }

    /// Read bytes 76–91 of the active 111-byte profile without changing
    /// modes. The caller must serialize file access. This is the stored
    /// mask, not a live override.
    pub async fn stored_game_mask(&self) -> Result<[u8; 16], Hidpp20Error> {
        let slot = self
            .active_slot()
            .await?
            .map(NonZeroU8::get)
            .filter(|slot| (1..=3).contains(slot))
            .ok_or(Hidpp20Error::UnsupportedResponse)?;
        let profile = self.read_file(7 + u16::from(slot), 111).await?;
        let mut mask = [0; 16];
        mask.copy_from_slice(&profile[76..92]);
        Ok(mask)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        channel::{
            HidppMessage,
            mock::{MockRawHidChannel, channel_with_reader},
        },
        feature::CreatableFeature,
    };
    use futures::future::{Either, select};
    use std::{pin::Pin, sync::Arc, task::Poll, time::Duration};

    /// Polls `work` until it has written report `i`, failing after a second.
    async fn await_report<F: Future>(
        mut work: Pin<&mut F>,
        handle: &crate::channel::mock::MockRawHidHandle,
        i: usize,
    ) {
        let written = futures::future::poll_fn(|cx| {
            assert!(
                work.as_mut().poll(cx).is_pending(),
                "the transfer ended before writing report {i}"
            );
            if handle.written_reports().len() > i {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });
        let deadline = futures_timer::Delay::new(Duration::from_secs(1));
        if let Either::Right(_) = select(std::pin::pin!(written), deadline).await {
            panic!("report {i} was not written within a second");
        }
    }

    /// Awaits `work`, failing after a second.
    async fn finish<F: Future>(work: Pin<&mut F>) -> F::Output {
        let deadline = futures_timer::Delay::new(Duration::from_secs(1));
        match select(work, deadline).await {
            Either::Left((output, _)) => output,
            Either::Right(_) => panic!("the transfer did not finish within a second"),
        }
    }

    /// Answers report `sent` with a long reply whose payload is all `fill`.
    async fn answer(handle: &crate::channel::mock::MockRawHidHandle, sent: &[u8], fill: u8) {
        let mut reply = [fill; 19];
        reply[..3].copy_from_slice(&sent[1..4]);
        handle.send_incoming(HidppMessage::Long(reply)).await;
    }

    #[test]
    fn file_cursor_crc_and_modes() {
        futures::executor::block_on(async {
            let (raw, handle) = MockRawHidChannel::new();
            let feature =
                ProfileManagementFeature::new(Arc::new(channel_with_reader(raw).await), 255, 9);
            let mut work = Box::pin(async {
                assert_eq!(feature.active_slot().await.unwrap().unwrap().get(), 1);
                feature.set_mode(OnboardMode::Onboard).await.unwrap();
                assert_eq!(feature.read_file(0x101, 17).await.unwrap(), vec![7; 17]);
                feature.write_tag(0x1b08, 0, &[]).await.unwrap_err();
                feature.write_tag(0x1b08, 0, b"123456789").await.unwrap();
            });
            for (i, (function, prefix)) in [
                (6, &[15][..]),
                (6, &[0]),
                (8, &[1, 1, 0, 17]),
                (12, &[0, 0]),
                (12, &[0, 16]),
                (2, &[0, 9]),
                (3, b"123456789"),
                (9, &[0x1b, 8, 0, 2, 0, 0, 9, 0xcb, 0xf4, 0x39, 0x26]),
            ]
            .into_iter()
            .enumerate()
            {
                futures::future::poll_fn(|cx| {
                    assert!(work.as_mut().poll(cx).is_pending());
                    if handle.written_reports().len() > i {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
                let reports = handle.written_reports();
                let sent = &reports[i];
                assert_eq!(sent[3] >> 4, function);
                assert_eq!(&sent[4..], request(prefix));
                let mut reply = [7; 19];
                reply[..3].copy_from_slice(&sent[1..4]);
                if function == 6 {
                    reply[3..6].copy_from_slice(&[3, 0, 1]);
                }
                handle.send_incoming(HidppMessage::Long(reply)).await;
            }
            work.await;
        });
    }

    #[test]
    fn file_selection_on_the_wire_keeps_the_next_file_waiting() {
        use crate::channel::{SEND_RESPONSE_TIMEOUT, STALE_REPLY_GRACE};

        const A: u16 = 0x108;
        const B: u16 = 0x109;
        futures::executor::block_on(async {
            let (raw, handle) = MockRawHidChannel::new();
            let feature =
                ProfileManagementFeature::new(Arc::new(channel_with_reader(raw).await), 255, 9);
            handle.park_writes();
            // The caller serializes transfers: file B is read once file A's
            // read has returned, successfully or not.
            let mut work = Box::pin(async {
                let a = feature.read_file(A, 16).await;
                let b = feature.read_file(B, 16).await;
                (a, b)
            });
            await_report(work.as_mut(), &handle, 0).await;

            // Past A's response deadline and the stale-header grace, A's
            // selection is still native. B's selection must not go out.
            let overtaken = futures::future::poll_fn(|cx| {
                if work.as_mut().poll(cx).is_ready() || handle.written_reports().len() > 1 {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            });
            let waited = futures_timer::Delay::new(
                STALE_REPLY_GRACE + Duration::from_millis(250) + SEND_RESPONSE_TIMEOUT,
            );
            if let Either::Left(_) = select(std::pin::pin!(overtaken), waited).await {
                panic!("file B's transfer started while file A's selection was on the wire");
            }

            handle.release_writes();
            for (i, fill) in [(0, 0), (1, 0xa), (2, 0), (3, 0xb)] {
                await_report(work.as_mut(), &handle, i).await;
                answer(&handle, &handle.written_reports()[i], fill).await;
            }
            let (a, b) = finish(work.as_mut()).await;
            assert_eq!(a.unwrap(), vec![0xa; 16]);
            assert_eq!(b.unwrap(), vec![0xb; 16]);
            let sent: Vec<_> = handle
                .written_reports()
                .iter()
                .map(|r| (r[3] >> 4, u16::from_be_bytes([r[4], r[5]])))
                .collect();
            assert_eq!(sent, [(8, A), (12, 0), (8, B), (12, 0)]);
        });
    }
}

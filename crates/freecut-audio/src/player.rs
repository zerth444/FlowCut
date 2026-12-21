//! Native output adapter; the exact same Consumer can run headlessly for QA.
use crate::transport::{Consumer, Transport};
use crate::{Error, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub struct AudioPlayer {
    pub transport: Transport,
    _stream: cpal::Stream,
}
impl AudioPlayer {
    pub fn open() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| Error::DeviceUnavailable("аудиовыход не найден".to_owned()))?;
        let supported = device.default_output_config().map_err(Error::from_device)?;
        let config = supported.config();
        let (transport, consumer) = Transport::headless(config.sample_rate.0);
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &config, consumer),
            cpal::SampleFormat::F64 => build::<f64>(&device, &config, consumer),
            cpal::SampleFormat::I8 => build::<i8>(&device, &config, consumer),
            cpal::SampleFormat::I16 => build::<i16>(&device, &config, consumer),
            cpal::SampleFormat::I32 => build::<i32>(&device, &config, consumer),
            cpal::SampleFormat::I64 => build::<i64>(&device, &config, consumer),
            cpal::SampleFormat::U8 => build::<u8>(&device, &config, consumer),
            cpal::SampleFormat::U16 => build::<u16>(&device, &config, consumer),
            cpal::SampleFormat::U32 => build::<u32>(&device, &config, consumer),
            cpal::SampleFormat::U64 => build::<u64>(&device, &config, consumer),
            f => {
                return Err(Error::DeviceUnavailable(format!(
                    "Формат аудиовыхода {f:?} не поддерживается"
                )));
            }
        }?;
        stream.play().map_err(Error::from_device)?;
        Ok(Self {
            transport,
            _stream: stream,
        })
    }
}
fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut consumer: Consumer,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                for frame in output.chunks_mut(channels) {
                    let [l, r] = consumer.read().unwrap_or_default();
                    if frame.len() == 1 {
                        frame[0] = T::from_sample((l + r) * 0.5);
                    } else {
                        frame[0] = T::from_sample(l);
                        frame[1] = T::from_sample(r);
                        frame[2..].fill(T::from_sample(0.0));
                    }
                }
            },
            |e| tracing::warn!("Аудиопоток завершён: {e}"),
            None,
        )
        .map_err(Error::from_device)
}

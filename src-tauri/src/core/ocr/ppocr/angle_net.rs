use super::types::{Angle, OcrError};
use super::utils::OcrUtils;
use rten::{Dimension, Model};
use rten_tensor::{AsView, NdTensor, Tensor};

const MEAN_VALUES: [f32; 3] = [127.5, 127.5, 127.5];
const NORM_VALUES: [f32; 3] = [1.0 / 127.5, 1.0 / 127.5, 1.0 / 127.5];
const ANGLE_DST_WIDTH: u32 = 192;
const ANGLE_DST_HEIGHT: u32 = 48;
const ANGLE_COLS: usize = 2;

pub struct AngleNet {
    model: Option<Model>,
    dst_width: u32,
    dst_height: u32,
}

impl std::fmt::Debug for AngleNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AngleNet")
            .field("loaded", &self.model.is_some())
            .field("dst_width", &self.dst_width)
            .field("dst_height", &self.dst_height)
            .finish()
    }
}

impl Default for AngleNet {
    fn default() -> Self {
        Self::new()
    }
}

impl AngleNet {
    pub fn new() -> Self {
        Self {
            model: None,
            dst_width: ANGLE_DST_WIDTH,
            dst_height: ANGLE_DST_HEIGHT,
        }
    }

    pub fn init_model(&mut self, path: &str) -> Result<(), OcrError> {
        let model = Model::load_file(path)?;
        if model.input_ids().is_empty() || model.output_ids().is_empty() {
            return Err(OcrError::InvalidModel(
                "方向分类模型缺少输入或输出节点".into(),
            ));
        }

        // 动态根据模型输入张量形状适配目标宽高（兼容 v4 的 48x192 与 v5 LCNet 的 80x160）
        let (dst_height, dst_width) = match model.input_shape(0) {
            Some(shape) => {
                let h = match shape.get(2) {
                    Some(Dimension::Fixed(d)) if *d > 0 => *d as u32,
                    _ => ANGLE_DST_HEIGHT,
                };
                let w = match shape.get(3) {
                    Some(Dimension::Fixed(d)) if *d > 0 => *d as u32,
                    _ => ANGLE_DST_WIDTH,
                };
                (h, w)
            }
            None => (ANGLE_DST_HEIGHT, ANGLE_DST_WIDTH),
        };
        self.dst_height = dst_height;
        self.dst_width = dst_width;
        self.model = Some(model);
        Ok(())
    }

    pub fn get_angles(
        &mut self,
        part_imgs: &[image::RgbImage],
        do_angle: bool,
        most_angle: bool,
    ) -> Result<Vec<Angle>, OcrError> {
        let mut angles = Vec::with_capacity(part_imgs.len());

        if do_angle {
            for img in part_imgs {
                let angle = self.get_angle(img)?;
                angles.push(angle);
            }
        } else {
            angles.extend(part_imgs.iter().map(|_| Angle::default()));
        }

        if do_angle && most_angle && !angles.is_empty() {
            let sum: i32 = angles.iter().map(|x| x.index).sum();
            let half_percent = angles.len() as f32 / 2.0;
            let most_angle_index = if (sum as f32) < half_percent { 0 } else { 1 };

            for angle in &mut angles {
                angle.index = most_angle_index;
            }
        }

        Ok(angles)
    }

    fn get_angle(&mut self, img_src: &image::RgbImage) -> Result<Angle, OcrError> {
        let model = self.model.as_ref().ok_or(OcrError::SessionNotInitialized)?;

        let angle_img = image::imageops::resize(
            img_src,
            self.dst_width,
            self.dst_height,
            image::imageops::FilterType::Triangle,
        );

        let input_tensors =
            OcrUtils::subtract_mean_normalize(&angle_img, &MEAN_VALUES, &NORM_VALUES);
        let shape = [1usize, 3, self.dst_height as usize, self.dst_width as usize];
        let (raw, _offset) = input_tensors.into_raw_vec_and_offset();
        let input_tensor = NdTensor::from_data(shape, raw);

        let output = model.run_one(input_tensor.into(), None)?;
        let score_tensor: Tensor<f32> = output
            .try_into()
            .map_err(|_| OcrError::InvalidModel("方向分类输出不是 f32 张量".into()))?;
        let scores: Vec<f32> = score_tensor.iter().copied().collect();
        Ok(Self::score_to_angle(&scores, ANGLE_COLS))
    }

    fn score_to_angle(src_data: &[f32], angle_cols: usize) -> Angle {
        let mut angle = Angle::default();
        let mut max_value = f32::MIN;
        let mut angle_index = 0i32;

        for (i, &value) in src_data.iter().take(angle_cols).enumerate() {
            if i == 0 || value > max_value {
                max_value = value;
                angle_index = i as i32;
            }
        }

        angle.index = angle_index;
        angle.score = max_value;
        angle
    }
}

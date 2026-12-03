//! 点击、滑动、按键与多种输入设备注入。
//!
//! 提供触控、鼠标、触控笔、指关节、触控板及表冠操作；按入口使用 Hypium RPC 或设备
//! 输入命令。归一化位置按当前显示尺寸换算，自定义轨迹编译为 PointerMatrix；
//! 速度、时长、压力和 API Level 要求分别在公开方法中说明。

use super::HmDriver;
use super::app::shell_quote;
use crate::gesture::Gesture;
use crate::keycode::KeyCode;
use crate::types::{
    CursorDirection, InputTextMode, KeyPressMode, MouseButton, Point, Position, SwipeArea,
    SwipeDirection,
};
use crate::{DriverError, Result};
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{debug, trace};

impl HmDriver {
    /// 通过按键码（原始值）发送普通按键事件。
    ///
    /// 按键码范围 0–3200；需要类型安全的按键码请使用 [`press_key_code`](Self::press_key_code) 或 [`KeyCode`]。
    ///
    /// 超出范围返回 [`DriverError::InvalidCoordinate`]；使用 `uitest uiInput keyEvent` 命令。
    pub async fn press_key(&self, key_code: u32) -> Result<()> {
        self.press_key_with_mode(key_code, KeyPressMode::Normal)
            .await
    }

    /// 按指定模式发送单个按键。
    ///
    /// 原始按键码范围为 0–3200。`Long` 和 `Double` 使用设备端 `uinput` 命令；
    /// 非法按键码返回 [`DriverError::InvalidCoordinate`]。
    pub async fn press_key_with_mode(&self, key_code: u32, mode: KeyPressMode) -> Result<()> {
        trace!(target: "hm_driver_rs::input", key_code, ?mode, "按键事件");
        if key_code > 3200 {
            return Err(DriverError::InvalidCoordinate("按键码超过 3200".into()));
        }
        self.send_key_mode(
            i32::try_from(key_code).expect("按键码已经限制为 3200 以下"),
            mode,
        )
        .await
    }

    /// 按 KeyPressMode 构造并执行按键命令；key_code 须为 -1..=3200，非法返回 InvalidCoordinate，HDC 错误原样返回。
    async fn send_key_mode(&self, key_code: i32, mode: KeyPressMode) -> Result<()> {
        if !(-1..=3200).contains(&key_code) {
            return Err(DriverError::InvalidCoordinate(
                "按键码必须位于 -1 到 3200".into(),
            ));
        }
        let command = match mode {
            KeyPressMode::Normal => format!("uitest uiInput keyEvent {key_code}"),
            KeyPressMode::Long => format!("uinput -K -l {key_code}"),
            KeyPressMode::Double => {
                format!("uinput -K -d {key_code} -u {key_code} -i 200 -d {key_code} -u {key_code}")
            }
        };
        self.inner.hdc.shell(command).await.map(|_| ())
    }

    /// 通过 [`KeyCode`] 枚举发送普通按键事件。
    ///
    /// 与原始值入口相同，支持枚举中的 `Unknown=-1`。
    pub async fn press_key_code(&self, key_code: KeyCode) -> Result<()> {
        self.press_key_code_with_mode(key_code, KeyPressMode::Normal)
            .await
    }

    /// 通过 [`KeyCode`] 枚举按指定模式发送单个按键。
    ///
    /// 支持枚举中的 `Unknown=-1`；模式命令与 [`press_key_with_mode`](Self::press_key_with_mode) 一致。
    pub async fn press_key_code_with_mode(
        &self,
        key_code: KeyCode,
        mode: KeyPressMode,
    ) -> Result<()> {
        trace!(target: "hm_driver_rs::input", key = %key_code.value(), ?mode, "按键(KeyCode)");
        self.send_key_mode(key_code.value(), mode).await
    }

    /// 在当前获得焦点的输入框中移动光标。
    ///
    /// `times` 为移动次数；零次不执行任何设备操作。
    pub async fn move_cursor(&self, direction: CursorDirection, times: u32) -> Result<()> {
        let key = match direction {
            CursorDirection::Left => KeyCode::DpadLeft,
            CursorDirection::Right => KeyCode::DpadRight,
            CursorDirection::Up => KeyCode::DpadUp,
            CursorDirection::Down => KeyCode::DpadDown,
            CursorDirection::Begin => KeyCode::MoveHome,
            CursorDirection::End => KeyCode::MoveEnd,
        };
        for _ in 0..times {
            self.press_key_code(key).await?;
        }
        Ok(())
    }

    /// 同时触发两个或三个组合键。
    ///
    /// 按键数不为 `2` 或 `3` 返回 [`DriverError::InvalidArgument`]，通过 RPC 注入。
    pub async fn press_key_combination(&self, key_codes: &[KeyCode]) -> Result<()> {
        if !(2..=3).contains(&key_codes.len()) {
            return Err(DriverError::InvalidArgument(
                "组合键必须包含两个或三个按键".into(),
            ));
        }
        let values: Vec<_> = key_codes.iter().map(|key| key.value()).collect();
        self.driver_call("triggerCombineKeys", json!(values))
            .await
            .map(|_| ())
    }

    /// 发送返回键。
    pub async fn go_back(&self) -> Result<()> {
        trace!(target: "hm_driver_rs::input", "返回键");
        self.press_key_code(KeyCode::Back).await
    }

    /// 发送主页键。
    pub async fn go_home(&self) -> Result<()> {
        trace!(target: "hm_driver_rs::input", "主页键");
        self.press_key_code(KeyCode::Home).await
    }

    /// 在指定绝对坐标处点击。
    pub async fn click(&self, point: Point) -> Result<()> {
        trace!(target: "hm_driver_rs::input", x = point.x, y = point.y, "点击");
        self.coordinate_call("click", json!([point.x, point.y]))
            .await
    }

    /// 在指定绝对或归一化坐标处点击。
    pub async fn click_position(&self, position: Position) -> Result<()> {
        self.click(self.absolute_position(position).await?).await
    }

    /// 在指定绝对坐标处双击。
    pub async fn double_click(&self, point: Point) -> Result<()> {
        trace!(target: "hm_driver_rs::input", x = point.x, y = point.y, "双击");
        self.coordinate_call("doubleClick", json!([point.x, point.y]))
            .await
    }

    /// 在指定绝对或归一化坐标处双击。
    pub async fn double_click_position(&self, position: Position) -> Result<()> {
        self.double_click(self.absolute_position(position).await?)
            .await
    }

    /// 在指定绝对坐标处长按。
    pub async fn long_click(&self, point: Point) -> Result<()> {
        trace!(target: "hm_driver_rs::input", x = point.x, y = point.y, "长按");
        self.coordinate_call("longClick", json!([point.x, point.y]))
            .await
    }

    /// 在指定绝对或归一化坐标处长按。
    pub async fn long_click_position(&self, position: Position) -> Result<()> {
        self.long_click(self.absolute_position(position).await?)
            .await
    }

    /// 在指定绝对坐标处长按给定时长。
    ///
    /// 使用设备端 `uinput -T`，时长大于零，按整数毫秒传递且须可表示为 `u32`，
    /// 非法时长返回 [`DriverError::InvalidArgument`]。
    pub async fn long_click_for(&self, point: Point, duration: Duration) -> Result<()> {
        let millis = duration_millis(duration, "触控长按时长")?;
        self.inner
            .hdc
            .shell(long_click_command(point, millis))
            .await
            .map(|_| ())
    }

    /// 在指定绝对或归一化位置长按给定时长。
    ///
    /// 位置按当前显示尺寸换算，时长规则见 [`long_click_for`](Self::long_click_for)。
    pub async fn long_click_position_for(
        &self,
        position: Position,
        duration: Duration,
    ) -> Result<()> {
        self.long_click_for(self.absolute_position(position).await?, duration)
            .await
    }

    /// 从起点滑动到终点，`speed` 为滑动速度（200–40000 像素/秒）。
    ///
    /// 速度非法返回 [`DriverError::InvalidCoordinate`]。
    pub async fn swipe(&self, from: Point, to: Point, speed: u32) -> Result<()> {
        trace!(target: "hm_driver_rs::input", from = %format!("({},{})", from.x, from.y), to = %format!("({},{})", to.x, to.y), speed, "滑动");
        if !(200..=40_000).contains(&speed) {
            return Err(DriverError::InvalidCoordinate(
                "滑动速度必须位于 200 到 40000".into(),
            ));
        }
        self.coordinate_call("swipe", json!([from.x, from.y, to.x, to.y, speed]))
            .await
    }

    /// 从起点滑动到终点，`duration_ms` 为滑动持续时间（毫秒）。
    /// 内部根据距离与持续时间自动计算所需速度，再调用底层 `swipe` API。
    ///
    /// 时长须大于零，计算速度按像素距离四舍五入并须落在 `200..=40000`；
    /// 不满足时返回 [`DriverError::InvalidCoordinate`]。
    pub async fn swipe_with_duration_ms(
        &self,
        from: Point,
        to: Point,
        duration_ms: u32,
    ) -> Result<()> {
        trace!(target: "hm_driver_rs::input", from = %format!("({},{})", from.x, from.y), to = %format!("({},{})", to.x, to.y), duration_ms, "滑动(持续毫秒)");
        if duration_ms == 0 {
            return Err(DriverError::InvalidCoordinate(
                "滑动持续时间必须大于 0".into(),
            ));
        }
        let dx = (to.x - from.x) as f64;
        let dy = (to.y - from.y) as f64;
        let distance = (dx * dx + dy * dy).sqrt();
        let speed = (distance / (duration_ms as f64 / 1000.0)).round() as u32;
        if !(200..=40_000).contains(&speed) {
            return Err(DriverError::InvalidCoordinate(format!(
                "根据距离({distance:.0}px)与持续时间({duration_ms}ms)计算出的滑动速度({speed})不在 200–40000 范围内"
            )));
        }
        self.coordinate_call("swipe", json!([from.x, from.y, to.x, to.y, speed]))
            .await
    }

    /// 从归一化或绝对坐标位置滑动到目标位置。
    ///
    /// 归一化坐标按当前显示尺寸换算，速度范围及错误见 [`swipe`](Self::swipe)。
    pub async fn swipe_positions(&self, from: Position, to: Position, speed: u32) -> Result<()> {
        let size = self.display_size().await?;
        self.swipe(from.resolve(size)?, to.resolve(size)?, speed)
            .await
    }

    /// 从一个绝对坐标拖拽到另一个绝对坐标。
    ///
    /// 速度为 `200..=40000`，超出范围返回 [`DriverError::InvalidArgument`]。
    pub async fn drag(&self, from: Point, to: Point, speed: u32) -> Result<()> {
        trace!(target: "hm_driver_rs::input", from = %format!("({},{})", from.x, from.y), to = %format!("({},{})", to.x, to.y), speed, "拖拽");
        validate_motion_speed(speed)?;
        self.driver_call("drag", json!([from.x, from.y, to.x, to.y, speed]))
            .await
            .map(|_| ())
    }

    /// 接受绝对或归一化坐标的拖拽操作。
    ///
    /// 归一化坐标按当前显示尺寸换算，速度约束见 [`drag`](Self::drag)。
    pub async fn drag_positions(&self, from: Position, to: Position, speed: u32) -> Result<()> {
        let size = self.display_size().await?;
        self.drag(from.resolve(size)?, to.resolve(size)?, speed)
            .await
    }

    /// 执行带固定步长的抛滑操作。
    ///
    /// 步长以像素计且大于零，速度为 `200..=40000`，非法参数返回 [`DriverError::InvalidArgument`]。
    pub async fn fling(&self, from: Point, to: Point, step_length: u32, speed: u32) -> Result<()> {
        validate_motion_speed(speed)?;
        if step_length == 0 {
            return Err(DriverError::InvalidArgument("抛滑步长必须大于 0".into()));
        }
        self.driver_call("fling", json!([from, to, step_length, speed]))
            .await
            .map(|_| ())
    }

    /// 接受绝对或归一化坐标的抛滑操作。
    ///
    /// 坐标按当前显示尺寸换算，步长和速度约束见 [`fling`](Self::fling)。
    pub async fn fling_positions(
        &self,
        from: Position,
        to: Position,
        step_length: u32,
        speed: u32,
    ) -> Result<()> {
        let size = self.display_size().await?;
        self.fling(from.resolve(size)?, to.resolve(size)?, step_length, speed)
            .await
    }

    /// 在指定区域内按方向滑动一定比例。
    ///
    /// `area` 指定滑动区域，`scale` 为有限数且满足 `0 < scale <= 1`，
    /// `speed` 为 `200..=40000`；无效区域、比例或速度返回 [`DriverError::InvalidCoordinate`]。
    pub async fn swipe_direction(
        &self,
        direction: SwipeDirection,
        area: SwipeArea,
        scale: f64,
        speed: u32,
    ) -> Result<()> {
        if !scale.is_finite() || !(0.0..=1.0).contains(&scale) || scale == 0.0 {
            return Err(DriverError::InvalidCoordinate(
                "方向滑动比例必须位于 0 到 1 之间".into(),
            ));
        }
        let bounds = area.resolve(self.display_size().await?)?;
        let center = bounds.center();
        let horizontal = (f64::from(bounds.width()) * scale / 2.0).round() as i32;
        let vertical = (f64::from(bounds.height()) * scale / 2.0).round() as i32;
        let (from, to) = match direction {
            SwipeDirection::Up => (
                Point::new(center.x, center.y + vertical),
                Point::new(center.x, center.y - vertical),
            ),
            SwipeDirection::Down => (
                Point::new(center.x, center.y - vertical),
                Point::new(center.x, center.y + vertical),
            ),
            SwipeDirection::Left => (
                Point::new(center.x + horizontal, center.y),
                Point::new(center.x - horizontal, center.y),
            ),
            SwipeDirection::Right => (
                Point::new(center.x - horizontal, center.y),
                Point::new(center.x + horizontal, center.y),
            ),
        };
        self.swipe(from, to, speed).await
    }

    /// 执行一个多指手势轨迹。
    ///
    /// 先按当前显示尺寸采样并创建 PointerMatrix，再注入；坐标解析、点数/时间编码及
    /// 设备 RPC 错误直接返回。轨迹约束见 [`Gesture`]。
    ///
    /// ```no_run
    /// use hm_driver_rs::{Gesture, GesturePath, HmDriver, Position};
    /// use std::time::Duration;
    ///
    /// # async fn example(driver: &HmDriver) -> hm_driver_rs::Result<()> {
    /// let path = GesturePath::new(
    ///     Position::normalized(0.2, 0.5)?,
    ///     Duration::from_millis(100),
    /// )?
    /// .move_to(Position::normalized(0.8, 0.5)?, Duration::from_millis(300))?;
    /// driver.perform_gesture(&Gesture::new(path)).await
    /// # }
    /// ```
    pub async fn perform_gesture(&self, gesture: &Gesture) -> Result<()> {
        debug!(target: "hm_driver_rs::input", "执行手势");
        let reference = self.create_pointer_matrix(gesture).await?;
        let result = async {
            self.driver_call(
                "injectMultiPointerAction",
                json!([reference, gesture.injection_speed_value()]),
            )
            .await
            .map(|_| ())
        }
        .await;
        self.queue_remote_reference(reference, self.generation());
        result
    }

    /// 使用一个或两个指关节点执行单次或双次敲击。
    ///
    /// 该能力需要 API Level 22 及以上；`points` 只能包含一到两个点，`times` 只能为 1 或 2。
    pub async fn knuckle_knock(&self, points: &[Point], times: u8) -> Result<()> {
        validate_knuckle_knock(points.len(), times)?;
        self.require_api_level(22, "指关节敲击").await?;
        let mut args: Vec<Value> = points.iter().map(|point| json!(point)).collect();
        args.push(json!(times));
        self.driver_call("knuckleKnock", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 使用绝对或归一化位置执行指关节敲击。
    ///
    /// 坐标按当前显示尺寸换算，点数、次数及 API Level 约束同 [`knuckle_knock`](Self::knuckle_knock)。
    pub async fn knuckle_knock_positions(&self, positions: &[Position], times: u8) -> Result<()> {
        validate_knuckle_knock(positions.len(), times)?;
        self.require_api_level(22, "指关节敲击").await?;
        let display = self.display_size().await?;
        let points = positions
            .iter()
            .copied()
            .map(|position| position.resolve(display))
            .collect::<Result<Vec<_>>>()?;
        self.knuckle_knock(&points, times).await
    }

    /// 使用指关节注入自定义轨迹。
    ///
    /// 该能力需要 API Level 22 及以上。
    ///
    /// 轨迹编译约束同 [`perform_gesture`](Self::perform_gesture)。
    pub async fn perform_knuckle_gesture(&self, gesture: &Gesture) -> Result<()> {
        self.require_api_level(22, "指关节轨迹").await?;
        let reference = self.create_pointer_matrix(gesture).await?;
        let result = self
            .driver_call(
                "injectKnucklePointerAction",
                json!([reference, gesture.injection_speed_value()]),
            )
            .await
            .map(|_| ());
        self.queue_remote_reference(reference, self.generation());
        result
    }

    /// 以指定中心、半径和速度执行指关节闭合圈选。
    ///
    /// 半径至少为 50 像素，速度必须位于 200 到 40000；该能力需要 API Level 22 及以上。
    pub async fn knuckle_select(&self, center: Point, radius: u32, speed: u32) -> Result<()> {
        let gesture = knuckle_circle_gesture(center, radius, speed)?;
        self.perform_knuckle_gesture(&gesture).await
    }

    /// 以绝对或归一化中心位置执行指关节闭合圈选。
    ///
    /// 坐标按当前显示尺寸换算，约束同 [`knuckle_select`](Self::knuckle_select)。
    pub async fn knuckle_select_position(
        &self,
        center: Position,
        radius: u32,
        speed: u32,
    ) -> Result<()> {
        self.require_api_level(22, "指关节圈选").await?;
        self.knuckle_select(self.absolute_position(center).await?, radius, speed)
            .await
    }

    /// 鼠标单击，支持同时按住最多两个键盘按键。
    ///
    /// `keys` 可为空；超过两个返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_click(
        &self,
        point: Point,
        button: MouseButton,
        keys: &[KeyCode],
    ) -> Result<()> {
        let args = mouse_button_args(point, button, keys)?;
        self.driver_call("mouseClick", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 在绝对或归一化位置执行鼠标单击。
    ///
    /// 坐标按当前显示尺寸换算；按键数规则见 [`mouse_click`](Self::mouse_click)。
    pub async fn mouse_click_position(
        &self,
        position: Position,
        button: MouseButton,
        keys: &[KeyCode],
    ) -> Result<()> {
        self.mouse_click(self.absolute_position(position).await?, button, keys)
            .await
    }

    /// 鼠标双击，支持同时按住最多两个键盘按键。
    ///
    /// `keys` 可为空；超过两个返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_double_click(
        &self,
        point: Point,
        button: MouseButton,
        keys: &[KeyCode],
    ) -> Result<()> {
        let args = mouse_button_args(point, button, keys)?;
        self.driver_call("mouseDoubleClick", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 鼠标长按，支持同时按住最多两个键盘按键。
    ///
    /// `keys` 可为空；超过两个返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_long_click(
        &self,
        point: Point,
        button: MouseButton,
        keys: &[KeyCode],
    ) -> Result<()> {
        let args = mouse_button_args(point, button, keys)?;
        self.driver_call("mouseLongClick", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 通过系统输入命令执行指定时长的鼠标长按。
    ///
    /// 使用设备端 `uinput -M`，时长大于零并按 `u32` 整数毫秒传递；
    /// 非法时长返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_long_click_for(
        &self,
        point: Point,
        button: MouseButton,
        duration: Duration,
    ) -> Result<()> {
        let millis = duration_millis(duration, "鼠标长按时长")?;
        self.inner
            .hdc
            .shell(format!(
                "uinput -M -m {} {} -d {} -i {} -u {}",
                point.x,
                point.y,
                button.value(),
                millis,
                button.value()
            ))
            .await
            .map(|_| ())
    }

    /// 滚动鼠标滚轮。正数向前/向上，负数向后/向下。
    ///
    /// `distance` 的绝对值作为滚轮步数，须非零；`keys` 最多两个，非法参数返回
    /// [`DriverError::InvalidArgument`]。
    pub async fn mouse_scroll(&self, point: Point, distance: i32, keys: &[KeyCode]) -> Result<()> {
        if distance == 0 {
            return Err(DriverError::InvalidArgument("鼠标滚轮距离不能为 0".into()));
        }
        validate_mouse_keys(keys)?;
        let mut args = vec![
            json!(point),
            json!(distance < 0),
            json!(distance.unsigned_abs()),
        ];
        args.extend(keys.iter().map(|key| json!(key.value())));
        self.driver_call("mouseScroll", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 将鼠标指针直接移动到指定坐标。
    pub async fn mouse_move_to(&self, point: Point) -> Result<()> {
        self.driver_call("mouseMoveTo", json!([point]))
            .await
            .map(|_| ())
    }

    /// 按给定速度沿轨迹移动鼠标。
    ///
    /// 速度为 `200..=40000`，超出范围返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_move(&self, from: Point, to: Point, speed: u32) -> Result<()> {
        validate_motion_speed(speed)?;
        self.driver_call("mouseMoveWithTrack", json!([from, to, speed]))
            .await
            .map(|_| ())
    }

    /// 按住鼠标左键拖拽。
    ///
    /// 速度为 `200..=40000`，超出范围返回 [`DriverError::InvalidArgument`]。
    pub async fn mouse_drag(&self, from: Point, to: Point, speed: u32) -> Result<()> {
        validate_motion_speed(speed)?;
        self.driver_call("mouseDrag", json!([from, to, speed]))
            .await
            .map(|_| ())
    }

    /// 触控笔点击。
    pub async fn pen_click(&self, point: Point) -> Result<()> {
        self.driver_call("penClick", json!([point]))
            .await
            .map(|_| ())
    }

    /// 触控笔双击。
    pub async fn pen_double_click(&self, point: Point) -> Result<()> {
        self.driver_call("penDoubleClick", json!([point]))
            .await
            .map(|_| ())
    }

    /// 触控笔长按，可指定 0 到 1 的压力。
    ///
    /// `pressure=None` 使用设备默认值，指定值须为有限数且在 `0.0..=1.0`，
    /// 非法值返回 [`DriverError::InvalidArgument`]。
    pub async fn pen_long_click(&self, point: Point, pressure: Option<f64>) -> Result<()> {
        validate_pressure(pressure)?;
        self.driver_call("penLongClick", json!([point, pressure]))
            .await
            .map(|_| ())
    }

    /// 触控笔滑动，可指定速度和压力。
    ///
    /// 速度为 `200..=40000`，压力规则同 [`pen_long_click`](Self::pen_long_click)；
    /// 非法参数返回 [`DriverError::InvalidArgument`]。
    pub async fn pen_swipe(
        &self,
        from: Point,
        to: Point,
        speed: u32,
        pressure: Option<f64>,
    ) -> Result<()> {
        validate_motion_speed(speed)?;
        validate_pressure(pressure)?;
        self.driver_call("penSwipe", json!([from, to, speed, pressure]))
            .await
            .map(|_| ())
    }

    /// 使用触控笔注入自定义轨迹。
    ///
    /// 轨迹编译约束同 [`perform_gesture`](Self::perform_gesture)，压力规则同
    /// [`pen_long_click`](Self::pen_long_click)。
    pub async fn perform_pen_gesture(
        &self,
        gesture: &Gesture,
        pressure: Option<f64>,
    ) -> Result<()> {
        validate_pressure(pressure)?;
        let reference = self.create_pointer_matrix(gesture).await?;
        let result = self
            .driver_call(
                "injectPenPointerAction",
                json!([reference, gesture.injection_speed_value(), pressure]),
            )
            .await
            .map(|_| ());
        self.queue_remote_reference(reference, self.generation());
        result
    }

    /// 模拟触控板多指滑动。
    ///
    /// `fingers` 为 `1..=10`，`hold_at_end` 控制末尾停留，`speed=None` 使用设备默认速度；
    /// 指定速度须为 `200..=40000`，非法参数返回 [`DriverError::InvalidArgument`]。
    pub async fn touchpad_swipe(
        &self,
        direction: SwipeDirection,
        fingers: u8,
        hold_at_end: bool,
        speed: Option<u32>,
    ) -> Result<()> {
        if !(1..=10).contains(&fingers) {
            return Err(DriverError::InvalidArgument(
                "触控板手指数量必须位于 1 到 10".into(),
            ));
        }
        if let Some(speed) = speed {
            validate_motion_speed(speed)?;
        }
        let mut options = serde_json::Map::new();
        options.insert("stay".into(), json!(hold_at_end));
        if let Some(speed) = speed {
            options.insert("speed".into(), json!(speed));
        }
        self.driver_call(
            "touchPadMultiFingerSwipe",
            json!([fingers, touchpad_direction(direction), options]),
        )
        .await
        .map(|_| ())
    }

    /// 旋转手表表冠。正步数为顺时针，负步数为逆时针。
    ///
    /// `steps` 须非零，`speed` 为可选的 `1..=500` 格/秒；非法值返回 [`DriverError::InvalidArgument`]。
    pub async fn rotate_crown(&self, steps: i32, speed: Option<u16>) -> Result<()> {
        if steps == 0 {
            return Err(DriverError::InvalidArgument("表冠步数不能为 0".into()));
        }
        if let Some(speed) = speed
            && !(1..=500).contains(&speed)
        {
            return Err(DriverError::InvalidArgument(
                "表冠速度必须位于 1 到 500 格/秒".into(),
            ));
        }
        let mut args = vec![json!(steps)];
        if let Some(speed) = speed {
            args.push(json!(speed));
        }
        self.driver_call("crownRotate", Value::Array(args))
            .await
            .map(|_| ())
    }

    /// 通过 `Driver.inputText` 在默认坐标 `(1, 1)` 处输入文本。
    pub async fn input_text(&self, text: &str) -> Result<()> {
        trace!(target: "hm_driver_rs::input", text, "输入文本");
        self.input_text_at_with_mode(Point::new(1, 1), text, None)
            .await
    }

    /// 在指定坐标通过 `Driver.inputText` 输入文本，并可指定输入模式。
    ///
    /// 文本不能包含 NUL。指定 [`InputTextMode`] 时要求 API Level 20 及以上；
    /// 已知版本不足返回 [`DriverError::Unsupported`]。`None` 不追加 RPC 参数。
    pub async fn input_text_at_with_mode(
        &self,
        point: Point,
        text: &str,
        mode: Option<InputTextMode>,
    ) -> Result<()> {
        validate_input_text(text)?;
        if mode.is_some() {
            self.require_api_level(20, "带模式文本输入").await?;
        }
        let mut args = vec![json!(point), json!(text)];
        if let Some(mode) = mode {
            args.push(json!(mode));
        }
        self.coordinate_call("inputText", Value::Array(args)).await
    }

    /// 在当前获得焦点的输入框中输入文本。
    ///
    /// 该能力要求 API Level 20 及以上，使用 `uitest uiInput text` 命令。
    /// 文本不能包含 NUL；已知版本不足返回 [`DriverError::Unsupported`]。
    pub async fn input_text_on_current_cursor(&self, text: &str) -> Result<()> {
        validate_input_text(text)?;
        self.require_api_level(20, "当前焦点文本输入").await?;
        self.inner
            .hdc
            .shell(format!("uitest uiInput text {}", shell_quote(text)))
            .await
            .map(|_| ())
    }

    /// 隐藏当前系统软键盘。
    ///
    /// 该能力依赖设备端 `testhelper`；工具不存在时返回 [`DriverError::Unsupported`]。
    pub async fn hide_keyboard(&self) -> Result<()> {
        self.ensure_testhelper("隐藏软键盘").await?;
        match self.inner.hdc.shell("testhelper hide-keyboard").await {
            Ok(output) => validate_hide_keyboard_output(&output.stdout),
            Err(error) if is_no_active_keyboard_error(&error) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// 清空当前获得焦点的输入框。
    ///
    /// 依次发送 Ctrl+A 和 Delete，两次操作后各等待 500 毫秒；按键失败直接返回。
    pub async fn clear_text_on_current_cursor(&self) -> Result<()> {
        self.press_key_combination(&[KeyCode::CtrlLeft, KeyCode::A])
            .await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.press_key_code(KeyCode::Delete).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(())
    }

    /// 等待 UI 连续空闲指定时长，最长等待 `timeout`。
    ///
    /// 两个时长均大于零，按 `u32` 整数毫秒传给设备，非法参数返回 [`DriverError::InvalidArgument`]。
    /// 此方法的主机 RPC 超时使用 `timeout + 1 秒`，覆盖默认 RPC 超时。
    pub async fn wait_for_idle(&self, idle_time: Duration, timeout: Duration) -> Result<()> {
        trace!(target: "hm_driver_rs::input", ?idle_time, ?timeout, "等待 UI 空闲");
        let idle_millis = duration_millis(idle_time, "UI 空闲时长")?;
        let timeout_millis = duration_millis(timeout, "UI 空闲等待超时")?;
        let rpc_timeout = timeout
            .checked_add(Duration::from_secs(1))
            .ok_or_else(|| DriverError::InvalidArgument("UI 空闲等待超时过大".into()))?;
        self.driver_call_with_timeout(
            "waitForIdle",
            json!([idle_millis, timeout_millis]),
            rpc_timeout,
        )
        .await
        .map(|_| ())
    }

    /// 编译手势并通过 PointerMatrix.create/setPoint 写入远端矩阵，返回引用；写入失败会排队清理引用并返回错误。
    async fn create_pointer_matrix(&self, gesture: &Gesture) -> Result<String> {
        let matrix = gesture.compile(self.display_size().await?)?;
        let total_points = matrix.first().map(Vec::len).unwrap_or_default();
        let reference = self
            .call_api_raw(
                "PointerMatrix.create",
                None,
                json!([matrix.len(), total_points]),
            )
            .await?
            .as_str()
            .ok_or_else(|| DriverError::Protocol("PointerMatrix.create 未返回远端引用".into()))?
            .to_owned();
        let result = async {
            for (finger_index, points) in matrix.iter().enumerate() {
                for (point_index, point) in points.iter().enumerate() {
                    self.call_api_raw(
                        "PointerMatrix.setPoint",
                        Some(&reference),
                        json!([
                            finger_index,
                            point_index,
                            {"x": point.encoded_x()?, "y": point.point.y}
                        ]),
                    )
                    .await?;
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            self.queue_remote_reference(reference, self.generation());
            return Err(error);
        }
        Ok(reference)
    }
}

/// 校验组合键并构造鼠标 API 参数数组；超过两个键返回 InvalidArgument。
fn mouse_button_args(point: Point, button: MouseButton, keys: &[KeyCode]) -> Result<Vec<Value>> {
    validate_mouse_keys(keys)?;
    let mut args = vec![json!(point), json!(button.value())];
    args.extend(keys.iter().map(|key| json!(key.value())));
    Ok(args)
}

/// 校验鼠标操作最多携带两个键；超限返回 InvalidArgument。
fn validate_mouse_keys(keys: &[KeyCode]) -> Result<()> {
    if keys.len() <= 2 {
        Ok(())
    } else {
        Err(DriverError::InvalidArgument(
            "鼠标组合操作最多支持两个键盘按键".into(),
        ))
    }
}

/// 校验触控笔压力为 None 或 0..=1 有限数；非法返回 InvalidArgument。
fn validate_pressure(pressure: Option<f64>) -> Result<()> {
    if pressure.is_none_or(|value| value.is_finite() && (0.0..=1.0).contains(&value)) {
        Ok(())
    } else {
        Err(DriverError::InvalidArgument(
            "触控笔压力必须位于 0 到 1".into(),
        ))
    }
}

/// 校验指关节敲击点数为 1..=2 且次数为 1..=2；非法返回 InvalidArgument。
fn validate_knuckle_knock(point_count: usize, times: u8) -> Result<()> {
    if !(1..=2).contains(&point_count) {
        return Err(DriverError::InvalidArgument(
            "指关节敲击必须包含一个或两个点".into(),
        ));
    }
    if !(1..=2).contains(&times) {
        return Err(DriverError::InvalidArgument(
            "指关节敲击次数必须为 1 或 2".into(),
        ));
    }
    Ok(())
}

/// 按中心、半径和速度生成闭合指关节圈选手势；半径、速度或坐标越界返回对应错误。
fn knuckle_circle_gesture(center: Point, radius: u32, speed: u32) -> Result<Gesture> {
    const SEGMENTS: u32 = 36;
    if radius < 50 {
        return Err(DriverError::InvalidArgument(
            "指关节圈选半径不能小于 50 像素".into(),
        ));
    }
    validate_motion_speed(speed)?;
    let radius = i32::try_from(radius)
        .map_err(|_| DriverError::InvalidArgument("指关节圈选半径超出范围".into()))?;
    let point_at = |index: u32| -> Result<Point> {
        let angle = std::f64::consts::TAU * f64::from(index) / f64::from(SEGMENTS);
        let x = f64::from(center.x) + f64::from(radius) * angle.cos();
        let y = f64::from(center.y) + f64::from(radius) * angle.sin();
        if x < f64::from(i32::MIN)
            || x > f64::from(i32::MAX)
            || y < f64::from(i32::MIN)
            || y > f64::from(i32::MAX)
        {
            return Err(DriverError::InvalidCoordinate(
                "指关节圈选轨迹超出坐标范围".into(),
            ));
        }
        Ok(Point::new(x.round() as i32, y.round() as i32))
    };
    let chord = 2.0 * f64::from(radius) * (std::f64::consts::PI / f64::from(SEGMENTS)).sin();
    let segment_millis = ((chord * 1_000.0 / f64::from(speed)).ceil() as u64).max(10);
    let mut path =
        crate::GesturePath::new(Position::Absolute(point_at(0)?), Duration::from_millis(10))?;
    for index in 1..=SEGMENTS {
        path = path.move_to(
            Position::Absolute(point_at(index)?),
            Duration::from_millis(segment_millis),
        )?;
    }
    Gesture::new(path)
        .sample_interval(Duration::from_millis(10))?
        .injection_speed(speed)
}

/// 把 SwipeDirection 映射为触控板 API 方向数值，不执行设备操作。
fn touchpad_direction(direction: SwipeDirection) -> u8 {
    match direction {
        SwipeDirection::Left => 0,
        SwipeDirection::Right => 1,
        SwipeDirection::Up => 2,
        SwipeDirection::Down => 3,
    }
}

/// 校验拖拽/抛滑的速度参数范围。
fn validate_motion_speed(speed: u32) -> Result<()> {
    if (200..=40_000).contains(&speed) {
        Ok(())
    } else {
        Err(DriverError::InvalidArgument(
            "操作速度必须位于 200 到 40000".into(),
        ))
    }
}

/// 拒绝包含 NUL 的输入文本；合法返回 ()，非法返回 InvalidArgument。
fn validate_input_text(text: &str) -> Result<()> {
    if text.contains('\0') {
        Err(DriverError::InvalidArgument(
            "输入文本不能包含 NUL 字符".into(),
        ))
    } else {
        Ok(())
    }
}

/// 将 Duration 转换为 u32 毫秒，校验非零且不溢出。
fn duration_millis(duration: Duration, name: &str) -> Result<u32> {
    if duration.is_zero() {
        return Err(DriverError::InvalidArgument(format!("{name}必须大于 0")));
    }
    u32::try_from(duration.as_millis())
        .map_err(|_| DriverError::InvalidArgument(format!("{name}超出 u32 毫秒范围")))
}

/// 生成触控长按 uinput 命令字符串，不执行设备操作。
fn long_click_command(point: Point, millis: u32) -> String {
    format!(
        "uinput -T -d {} {} -i {} -u {} {}",
        point.x, point.y, millis, point.x, point.y
    )
}

/// 接受隐藏成功、无活动键盘幂等提示或无错误文本；其他输出返回 Unsupported。
fn validate_hide_keyboard_output(output: &str) -> Result<()> {
    let normalized = output.trim();
    let lower = normalized.to_ascii_lowercase();
    if normalized.contains("Keyboard hidden successfully.")
        || normalized.contains("Error: No active input method keyboard.")
        || (!normalized.is_empty() && !lower.contains("error") && !lower.contains("fail"))
    {
        Ok(())
    } else {
        Err(DriverError::Unsupported(format!(
            "设备无法隐藏软键盘：{}",
            if normalized.is_empty() {
                "testhelper 未返回结果"
            } else {
                normalized
            }
        )))
    }
}

/// 判断 HDC 错误是否明确表示无活动输入法键盘，用于幂等处理。
fn is_no_active_keyboard_error(error: &DriverError) -> bool {
    matches!(
        error,
        DriverError::HdcCommand { message, .. }
            if message.contains("Error: No active input method keyboard.")
    )
}

#[cfg(test)]
mod extended_input_tests {
    use super::*;
    use crate::rpc::{ApiDialect, RpcClient};
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    struct HdcStep {
        arguments: Vec<String>,
        result: crate::Result<String>,
    }

    fn shell_step(command: &str) -> HdcStep {
        HdcStep {
            arguments: vec!["shell".into(), command.into()],
            result: Ok(String::new()),
        }
    }

    async fn mock_hdc_driver(
        steps: Vec<HdcStep>,
        api_level: Option<u32>,
    ) -> (HmDriver, Arc<StdMutex<VecDeque<HdcStep>>>) {
        use crate::hdc::{CommandOutput, HdcRunner};

        let pending = Arc::new(StdMutex::new(VecDeque::from(steps)));
        let handler_pending = pending.clone();
        let hdc = HdcRunner::with_test_handler(move |arguments| {
            let arguments: Vec<_> = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            let expected = handler_pending
                .lock()
                .unwrap()
                .pop_front()
                .expect("非预期 HDC 调用");
            assert_eq!(arguments, expected.arguments);
            expected.result.map(|stdout| CommandOutput {
                stdout,
                stderr: String::new(),
                status: 0,
            })
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let rpc = RpcClient::connect(
            listener.local_addr().unwrap().port(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            4096,
        )
        .await
        .unwrap();
        let mut driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level);
        Arc::get_mut(&mut driver.inner).unwrap().hdc = hdc;
        (driver, pending)
    }

    async fn scripted_driver(
        api_level: Option<u32>,
        responses: Vec<Value>,
    ) -> (HmDriver, Arc<Mutex<Vec<(String, Value)>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for result in responses {
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                server_calls.lock().await.push((
                    request["params"]["api"].as_str().unwrap().to_owned(),
                    request["params"]["args"].clone(),
                ));
                let response = json!({
                    "request_id": request["request_id"],
                    "result": result,
                    "exception": null
                });
                writer
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .await
                    .unwrap();
                writer.write_all(b"\n").await.unwrap();
            }
        });
        let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
            .await
            .unwrap();
        (
            HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level),
            calls,
        )
    }

    #[tokio::test]
    async fn key_modes_use_official_commands_and_existing_methods_stay_normal() {
        let (driver, pending) = mock_hdc_driver(
            vec![
                shell_step("uitest uiInput keyEvent 7"),
                shell_step("uinput -K -l 7"),
                shell_step("uinput -K -d 7 -u 7 -i 200 -d 7 -u 7"),
                shell_step("uitest uiInput keyEvent 1"),
                shell_step("uinput -K -l 18"),
            ],
            Some(20),
        )
        .await;

        driver.press_key(7).await.unwrap();
        driver
            .press_key_with_mode(7, KeyPressMode::Long)
            .await
            .unwrap();
        driver
            .press_key_with_mode(7, KeyPressMode::Double)
            .await
            .unwrap();
        driver.press_key_code(KeyCode::Home).await.unwrap();
        driver
            .press_key_code_with_mode(KeyCode::Power, KeyPressMode::Long)
            .await
            .unwrap();
        assert!(pending.lock().unwrap().is_empty());

        let (driver, pending) = mock_hdc_driver(Vec::new(), Some(20)).await;
        assert!(matches!(
            driver
                .press_key_with_mode(3_201, KeyPressMode::Normal)
                .await,
            Err(DriverError::InvalidCoordinate(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn current_cursor_input_checks_api_and_quotes_text() {
        let text = "a'; echo unsafe\n正文  ";
        let quoted = "'a'\\''; echo unsafe\n正文  '";
        let command = format!("uitest uiInput text {quoted}");
        assert_eq!(shell_quote(text), quoted);

        for (api_level, supported) in [(Some(19), false), (Some(20), true), (None, true)] {
            let steps = if supported {
                vec![shell_step(&command)]
            } else {
                Vec::new()
            };
            let (driver, pending) = mock_hdc_driver(steps, api_level).await;
            let result = driver.input_text_on_current_cursor(text).await;
            if supported {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(DriverError::Unsupported(_))));
            }
            assert!(pending.lock().unwrap().is_empty());
        }

        let (driver, pending) = mock_hdc_driver(Vec::new(), Some(20)).await;
        assert!(matches!(
            driver.input_text_on_current_cursor("a\0b").await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn move_cursor_repeats_keys_and_zero_is_noop() {
        let (driver, pending) = mock_hdc_driver(
            vec![
                shell_step("uitest uiInput keyEvent 2014"),
                shell_step("uitest uiInput keyEvent 2014"),
                shell_step("uitest uiInput keyEvent 2014"),
                shell_step("uitest uiInput keyEvent 2082"),
            ],
            Some(20),
        )
        .await;

        driver.move_cursor(CursorDirection::Left, 3).await.unwrap();
        driver.move_cursor(CursorDirection::End, 1).await.unwrap();
        driver.move_cursor(CursorDirection::Right, 0).await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn driver_input_text_mode_controls_rpc_arguments() {
        let (driver, calls) =
            scripted_driver(Some(20), vec![Value::Null, Value::Null, Value::Null]).await;
        driver.input_text("legacy").await.unwrap();
        driver
            .input_text_at_with_mode(Point::new(3, 4), "plain", None)
            .await
            .unwrap();
        driver
            .input_text_at_with_mode(
                Point::new(5, 6),
                "styled",
                Some(InputTextMode::default().paste(false).addition(true)),
            )
            .await
            .unwrap();

        assert_eq!(
            *calls.lock().await,
            vec![
                (
                    "Driver.inputText".into(),
                    json!([{"x": 1, "y": 1}, "legacy"]),
                ),
                (
                    "Driver.inputText".into(),
                    json!([{"x": 3, "y": 4}, "plain"]),
                ),
                (
                    "Driver.inputText".into(),
                    json!([
                        {"x": 5, "y": 6},
                        "styled",
                        {"paste": false, "addition": true}
                    ]),
                ),
            ]
        );
    }

    #[tokio::test]
    async fn driver_input_text_mode_checks_known_api_level_and_accepts_unknown() {
        for (api_level, supported) in [(Some(19), false), (Some(20), true), (None, true)] {
            let responses = if supported {
                vec![Value::Null]
            } else {
                Vec::new()
            };
            let (driver, calls) = scripted_driver(api_level, responses).await;
            let result = driver
                .input_text_at_with_mode(
                    Point::new(1, 2),
                    "text",
                    Some(InputTextMode::default().paste(true)),
                )
                .await;
            if supported {
                result.unwrap();
                assert_eq!(
                    *calls.lock().await,
                    vec![(
                        "Driver.inputText".into(),
                        json!([{"x": 1, "y": 2}, "text", {"paste": true}]),
                    )]
                );
            } else {
                assert!(matches!(result, Err(DriverError::Unsupported(_))));
                assert!(calls.lock().await.is_empty());
            }
        }

        let (driver, calls) = scripted_driver(Some(20), Vec::new()).await;
        assert!(matches!(
            driver
                .input_text_at_with_mode(Point::new(1, 2), "a\0b", None)
                .await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(calls.lock().await.is_empty());
    }

    #[test]
    fn builds_touch_long_click_command_and_validates_duration() {
        assert_eq!(
            long_click_command(Point::new(10, 20), 1_500),
            "uinput -T -d 10 20 -i 1500 -u 10 20"
        );
        assert!(matches!(
            duration_millis(Duration::ZERO, "触控长按时长"),
            Err(DriverError::InvalidArgument(_))
        ));
    }

    #[test]
    fn accepts_idempotent_hide_keyboard_outputs() {
        assert!(validate_hide_keyboard_output("Keyboard hidden successfully.\n").is_ok());
        assert!(validate_hide_keyboard_output("Error: No active input method keyboard.\n").is_ok());
        assert!(matches!(
            validate_hide_keyboard_output("Error: unsupported command"),
            Err(DriverError::Unsupported(_))
        ));
        assert!(matches!(
            validate_hide_keyboard_output(""),
            Err(DriverError::Unsupported(_))
        ));
        assert!(is_no_active_keyboard_error(&DriverError::HdcCommand {
            code: Some(0),
            message: "stdout: Error: No active input method keyboard.".into(),
        }));
        assert!(!is_no_active_keyboard_error(&DriverError::HdcCommand {
            code: Some(1),
            message: "stdout: Error: unsupported command".into(),
        }));
    }

    #[test]
    fn validates_knuckle_arguments_and_builds_closed_circle() {
        assert!(validate_knuckle_knock(1, 1).is_ok());
        assert!(validate_knuckle_knock(2, 2).is_ok());
        for (points, times) in [(0, 1), (3, 1), (1, 0), (1, 3)] {
            assert!(matches!(
                validate_knuckle_knock(points, times),
                Err(DriverError::InvalidArgument(_))
            ));
        }
        assert!(matches!(
            knuckle_circle_gesture(Point::new(100, 100), 49, 2_000),
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(knuckle_circle_gesture(Point::new(100, 100), 50, 199).is_err());
        assert!(knuckle_circle_gesture(Point::new(100, 100), 50, 40_001).is_err());

        let matrix = knuckle_circle_gesture(Point::new(200, 300), 50, 2_000)
            .unwrap()
            .compile(crate::DisplaySize {
                width: 1_000,
                height: 1_000,
            })
            .unwrap();
        assert_eq!(matrix.len(), 1);
        assert_eq!(matrix[0].len(), 38);
        assert_eq!(matrix[0].first().unwrap().point, Point::new(250, 300));
        assert_eq!(matrix[0].last().unwrap().point, Point::new(250, 300));
        assert_eq!(matrix[0].first().unwrap().interval_millis, 10);
    }

    #[tokio::test]
    async fn sends_mouse_pen_touchpad_and_crown_calls() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for _ in 0..4 {
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                server_calls.lock().await.push((
                    request["params"]["api"].as_str().unwrap().to_owned(),
                    request["params"]["args"].clone(),
                ));
                let response = json!({
                    "request_id": request["request_id"],
                    "result": null,
                    "exception": null
                });
                writer
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .await
                    .unwrap();
                writer.write_all(b"\n").await.unwrap();
            }
        });
        let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
            .await
            .unwrap();
        let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
        driver
            .mouse_click(Point::new(10, 20), MouseButton::Right, &[KeyCode::CtrlLeft])
            .await
            .unwrap();
        driver
            .pen_swipe(Point::new(1, 2), Point::new(30, 40), 800, Some(0.5))
            .await
            .unwrap();
        driver
            .touchpad_swipe(SwipeDirection::Up, 3, true, Some(2_000))
            .await
            .unwrap();
        driver.rotate_crown(-5, Some(60)).await.unwrap();

        assert_eq!(
            *calls.lock().await,
            vec![
                (
                    "Driver.mouseClick".into(),
                    json!([{"x": 10, "y": 20}, 1, KeyCode::CtrlLeft.value()])
                ),
                (
                    "Driver.penSwipe".into(),
                    json!([{"x": 1, "y": 2}, {"x": 30, "y": 40}, 800, 0.5])
                ),
                (
                    "Driver.touchPadMultiFingerSwipe".into(),
                    json!([3, 2, {"stay": true, "speed": 2000}])
                ),
                ("Driver.crownRotate".into(), json!([-5, 60]))
            ]
        );
    }
}

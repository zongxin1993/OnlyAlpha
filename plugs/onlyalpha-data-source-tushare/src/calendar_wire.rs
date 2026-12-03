//! 在 WIT 和冻结的 Domain 日历之间转换，保留特殊交易日与会话版本。
use super::wire::{Calendar, Schedule, Session};
use onlyalpha_domain::{
    calendar::*,
    time::{OnlyTimeZone, OnlyTradingDay},
};

fn session(s: &Session) -> Option<OnlyTradingSession> {
    OnlyTradingSession::new(OnlyTradingSessionInput {
        name: s.name.clone(),
        opens_at: s.opens_at.parse().ok()?,
        closes_at: s.closes_at.parse().ok()?,
        session_type: s.kind.parse().ok()?,
        belongs_to_trading_day_offset: s.trading_day_offset,
        allows_orders: s.orders,
        allows_market_data: s.market_data,
    })
    .ok()
}
pub fn template(venue: &str, c: &Calendar) -> Option<OnlyTradingCalendar> {
    if c.venue != venue || c.timezone != "Asia/Shanghai" {
        return None;
    }
    OnlyTradingCalendar::new(OnlyTradingCalendarInput {
        calendar_id: c.id.parse().ok()?,
        venue_id: c.venue.parse().ok()?,
        timezone: OnlyTimeZone::new(&c.timezone).ok()?,
        session_profile_id: c.profile.as_deref().map(str::parse).transpose().ok()?,
        sessions: c.sessions.iter().map(session).collect::<Option<_>>()?,
        special_schedules: c
            .special
            .iter()
            .map(|s| {
                OnlySessionSchedule::new(OnlySessionScheduleInput {
                    trading_day: OnlyTradingDay::new(s.day.parse().ok()?).ok()?,
                    is_closed: s.closed,
                    sessions: s.sessions.iter().map(session).collect::<Option<_>>()?,
                })
                .ok()
            })
            .collect::<Option<_>>()?,
        holidays: c
            .holidays
            .iter()
            .map(|s| s.parse().ok())
            .collect::<Option<_>>()?,
        weekend_days: c
            .weekend
            .iter()
            .map(|n| i8::try_from(*n).ok())
            .collect::<Option<_>>()?,
        calendar_version: c.version.parse().ok()?,
        effective_from: c
            .effective_from
            .as_deref()
            .map(str::parse)
            .transpose()
            .ok()?,
        effective_to: c.effective_to.as_deref().map(str::parse).transpose().ok()?,
    })
    .ok()
}
fn wire_session(s: &OnlyTradingSession) -> Session {
    Session {
        name: s.name().clone(),
        opens_at: s.opens_at().to_string(),
        closes_at: s.closes_at().to_string(),
        kind: s.session_type().as_str().into(),
        trading_day_offset: *s.belongs_to_trading_day_offset(),
        orders: *s.allows_orders(),
        market_data: *s.allows_market_data(),
    }
}
pub fn project(c: &OnlyTradingCalendar) -> Calendar {
    Calendar {
        id: c.calendar_id().to_string(),
        venue: c.venue_id().to_string(),
        timezone: c.timezone().name().into(),
        profile: c.session_profile_id().as_ref().map(ToString::to_string),
        sessions: c.sessions().iter().map(wire_session).collect(),
        holidays: c.holidays().iter().map(ToString::to_string).collect(),
        weekend: c.weekend_days().iter().map(|n| *n as u8).collect(),
        special: c
            .special_schedules()
            .iter()
            .map(|s| Schedule {
                day: s.trading_day().value().to_string(),
                closed: *s.is_closed(),
                sessions: s.sessions().iter().map(wire_session).collect(),
            })
            .collect(),
        version: c.calendar_version().to_string(),
        effective_from: c.effective_from().map(|d| d.to_string()),
        effective_to: c.effective_to().map(|d| d.to_string()),
    }
}

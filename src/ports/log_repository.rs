//! A reader owns its cursor. Polling consumes complete records in storage order.
use crate::domain::log::LogEvent;
use std::io;

pub trait LogRepository: Send {
    fn read_new(&mut self, visit: &mut dyn FnMut(LogEvent) -> io::Result<()>) -> io::Result<()>;
}

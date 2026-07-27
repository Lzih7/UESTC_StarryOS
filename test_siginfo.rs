pub trait SignalInfoExt {
    fn set_sender_pid(&mut self, pid: i32);
    fn set_sender_uid(&mut self, uid: u32);
}

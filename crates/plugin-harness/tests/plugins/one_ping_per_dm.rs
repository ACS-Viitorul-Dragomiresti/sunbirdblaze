use phoenix_runtime::{
   Tweak,
   discord,
};
use plugin_harness::{
   Event,
   Message,
   scenario,
};

scenario!(only_a_confirmed_read_resets_the_dm, |app| {
   let user = app.user().id();
   for (channel, id) in [(1, 900), (2, 901)] {
      let _ = app.receive(
         Event::MessageCreate,
         &Message::new(id).by(user).in_channel(channel),
      );
   }

   // A bulk ACK with no matching read state must not reset every DM.
   for path in ["read-states/ack-bulk", "channels/1/messages/900/ack"] {
      let url = format!("https://discord.com/api/v9/{path}");
      let response = discord::watch_response("POST", &url).expect("the ACK response hook");
      let _ = discord::run_response_hooks(response, 204, Vec::new());
      app.elapse(std::time::Duration::from_millis(10));
   }

   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(902).by(user).in_channel(1),
   );
   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(903).by(user).in_channel(2),
   );
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(903)]);
});

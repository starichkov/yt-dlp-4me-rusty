use super::map_notification_result;

#[test]
fn notification_result_maps_success() {
    assert_eq!(map_notification_result::<_, String>(Ok("shown")), Ok(()));
}

#[test]
fn notification_result_maps_error_to_string() {
    assert_eq!(
        map_notification_result::<(), _>(Err("backend unavailable")),
        Err("backend unavailable".to_owned())
    );
}

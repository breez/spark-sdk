use super::*;

#[test]
fn requests_accumulate_until_funded() {
    let service = RestockService::new(Wakeup::new());
    service.request(1024, 2);
    service.request(1024, 3);
    service.request(64, 1);
    assert_eq!(service.pending().get(&1024), Some(&5));

    service.fulfil(&HashMap::from([(1024, 4), (64, 1)]));
    assert_eq!(service.pending(), HashMap::from([(1024, 1)]));
}

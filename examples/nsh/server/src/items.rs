use list_api::{Change, Item, ItemsServer, NewItem};
use quoll::{Error, Events, Response, Result};

use crate::App;

impl ItemsServer for App {
    async fn list(&self) -> Result<Response<Vec<Item>>> {
        Ok(Response::new(self.list.items()))
    }

    async fn add(&self, item: NewItem) -> Result<Response<Item>> {
        if item.text.trim().is_empty() {
            return Err(Error::bad_request("the text of an item is blank"));
        }

        Ok(Response::new(self.list.add(item.text)))
    }

    async fn tick(&self, id: u64, done: bool) -> Result<Response<Item>> {
        self.list
            .tick(id, done)
            .map(Response::new)
            .ok_or_else(|| Error::not_found("no such item"))
    }

    async fn events(&self) -> Result<Response<Events<Change>>> {
        Ok(Response::new(Events::new(self.list.watch())))
    }
}

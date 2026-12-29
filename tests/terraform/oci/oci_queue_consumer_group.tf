# verifies(L1): oci/queue: CreateQueue, DeleteQueue, GetQueue, CreateConsumerGroup, DeleteConsumerGroup, GetConsumerGroup

resource "oci_queue_queue" "q" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-queue"
}

resource "oci_queue_consumer_group" "test" {
  queue_id     = oci_queue_queue.q.id
  display_name = "workers"
}

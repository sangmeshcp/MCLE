# verifies(L2): aws/iot: CreateThing, DescribeThing, DeleteThing, CreateThingType, DescribeThingType, DeprecateThingType, ListTagsForResource

resource "aws_iot_thing_type" "this" {
  name = "mcle-tf-type"
  tags = { env = "test" }
}

resource "aws_iot_thing" "this" {
  name            = "mcle-tf-thing"
  thing_type_name = aws_iot_thing_type.this.name
  attributes      = { site = "north" }
}

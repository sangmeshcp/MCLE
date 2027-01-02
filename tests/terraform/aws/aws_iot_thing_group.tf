# verifies(L2): aws/iot: CreateThingGroup, DescribeThingGroup, DeleteThingGroup, AddThingToThingGroup, RemoveThingFromThingGroup, ListThingGroupsForThing

resource "aws_iot_thing_group" "parent" {
  name = "mcle-tf-fleet"
}

resource "aws_iot_thing_group" "this" {
  name              = "mcle-tf-north"
  parent_group_name = aws_iot_thing_group.parent.name
  properties {
    description = "terraform"
    attribute_payload {
      attributes = { site = "north" }
    }
  }
  tags = { env = "test" }
}

resource "aws_iot_thing" "member" {
  name = "mcle-tf-member"
}

resource "aws_iot_thing_group_membership" "this" {
  thing_name       = aws_iot_thing.member.name
  thing_group_name = aws_iot_thing_group.this.name
}
